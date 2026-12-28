mod engine;
mod tools;

use engine::{Engine, SetupInfo};
use futures_util::StreamExt;
use serde::Serialize;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tauri::{AppHandle, Emitter, Manager, RunEvent, State};
use tauri_plugin_notification::NotificationExt;
use tauri_plugin_updater::{Update, UpdaterExt};
use tokio::sync::Notify;

const PLACEHOLDER_PUBKEY: &str = "REPLACE_WITH_TAURI_PUBLIC_KEY";

#[derive(Clone)]
struct CancelHandle {
    cancelled: Arc<AtomicBool>,
    notify: Arc<Notify>,
}

impl CancelHandle {
    fn new() -> Self {
        Self {
            cancelled: Arc::new(AtomicBool::new(false)),
            notify: Arc::new(Notify::new()),
        }
    }

    fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        self.notify.notify_waiters();
    }

    fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    async fn wait_cancelled(&self) {
        if self.is_cancelled() {
            return;
        }
        self.notify.notified().await;
    }
}

struct AppState {
    engine: Arc<Engine>,
    active_cancel: Mutex<Option<CancelHandle>>,
    pending_update: Mutex<Option<(Update, Vec<u8>)>>,
    installing_update: AtomicBool,
}

impl AppState {
    fn new() -> Self {
        Self {
            engine: Arc::new(Engine::new()),
            active_cancel: Mutex::new(None),
            pending_update: Mutex::new(None),
            installing_update: AtomicBool::new(false),
        }
    }

    fn replace_cancel(&self, next: CancelHandle) {
        if let Ok(mut guard) = self.active_cancel.lock() {
            if let Some(prev) = guard.take() {
                prev.cancel();
            }
            *guard = Some(next);
        }
    }

    fn clear_cancel_if_same(&self, handle: &CancelHandle) {
        if let Ok(mut guard) = self.active_cancel.lock() {
            if let Some(current) = guard.as_ref() {
                if Arc::ptr_eq(&current.cancelled, &handle.cancelled) {
                    *guard = None;
                }
            }
        }
    }

    fn stop_active(&self) {
        if let Ok(mut guard) = self.active_cancel.lock() {
            if let Some(handle) = guard.take() {
                handle.cancel();
            }
        }
    }

    fn has_pending_update(&self) -> bool {
        self.pending_update
            .lock()
            .map(|g| g.is_some())
            .unwrap_or(false)
    }

    fn install_pending_update_once(&self) {
        if self
            .installing_update
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return;
        }
        let pending = self.pending_update.lock().ok().and_then(|mut g| g.take());
        if let Some((update, bytes)) = pending {
            if let Err(e) = update.install(bytes) {
                eprintln!("[updater] Failed to install pending update on exit: {e}");
            }
        }
    }
}

#[derive(Debug, Serialize)]
pub struct ChatReply {
    pub role: String,
    pub content: String,
    pub thinking: String,
    pub tool_calls: Vec<Value>,
}

#[tauri::command]
async fn setup(
    app: AppHandle,
    state: State<'_, AppState>,
    model: Option<String>,
) -> Result<SetupInfo, String> {
    state.engine.ensure_ready(&app, model).await
}

#[tauri::command]
async fn stop(state: State<'_, AppState>) -> Result<(), String> {
    state.stop_active();
    Ok(())
}

#[tauri::command]
fn notify_done(app: AppHandle, title: String, body: String) {
    let _ = app
        .notification()
        .builder()
        .title(title)
        .body(body)
        .show();
}

#[tauri::command]
async fn chat(
    app: AppHandle,
    state: State<'_, AppState>,
    messages: Vec<Value>,
    tools: Option<Vec<Value>>,
    think: Option<bool>,
    model: Option<String>,
    options: Option<Value>,
) -> Result<ChatReply, String> {
    let requested_model = model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string());

    let info = match state.engine.current_info() {
        Some(existing)
            if requested_model.is_none() || requested_model.as_deref() == Some(existing.model.as_str()) =>
        {
            existing
        }
        _ => state.engine.ensure_ready(&app, requested_model).await?,
    };

    let cancel = CancelHandle::new();
    state.replace_cancel(cancel.clone());

    let mut merged_options = match options {
        Some(Value::Object(map)) => map,
        _ => serde_json::Map::new(),
    };
    merged_options
        .entry("num_ctx".to_string())
        .or_insert_with(|| json!(8192));

    // IMPORTANT: `think` MUST be a top-level field in Ollama's /api/chat payload.
    // Ollama silently ignores `think` if placed inside `options`.
    let mut payload = serde_json::Map::new();
    payload.insert("model".to_string(), json!(info.model));
    payload.insert("messages".to_string(), Value::Array(messages));
    payload.insert("stream".to_string(), json!(true));
    payload.insert("think".to_string(), json!(think.unwrap_or(false)));
    payload.insert("options".to_string(), Value::Object(merged_options));

    if let Some(tool_list) = tools {
        if !tool_list.is_empty() {
            payload.insert("tools".to_string(), Value::Array(tool_list));
        }
    }

    let endpoint = format!("{}/api/chat", info.url);
    let resp_fut = state
        .engine
        .client()
        .post(&endpoint)
        .json(&Value::Object(payload))
        .send();

    let resp = tokio::select! {
        _ = cancel.wait_cancelled() => {
            state.clear_cancel_if_same(&cancel);
            return Err("Stopped by user.".to_string());
        }
        res = resp_fut => res.map_err(|e| {
            state.clear_cancel_if_same(&cancel);
            format!("Chat request failed: {e}")
        })?,
    };

    if !resp.status().is_success() {
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        state.clear_cancel_if_same(&cancel);
        return Err(format!("Ollama returned HTTP {status}: {body}"));
    }

    let mut stream = resp.bytes_stream();
    let mut line_buf = String::new();
    let mut role = "assistant".to_string();
    let mut content = String::new();
    let mut thinking = String::new();
    let mut tool_calls: Vec<Value> = Vec::new();

    loop {
        let next_item = tokio::select! {
            _ = cancel.wait_cancelled() => {
                state.clear_cancel_if_same(&cancel);
                return Err("Stopped by user.".to_string());
            }
            item = stream.next() => item,
        };

        let Some(chunk_res) = next_item else {
            break;
        };

        let chunk = chunk_res.map_err(|e| {
            state.clear_cancel_if_same(&cancel);
            format!("Stream error: {e}")
        })?;

        line_buf.push_str(&String::from_utf8_lossy(&chunk));

        while let Some(newline_pos) = line_buf.find('\n') {
            let line = line_buf[..newline_pos].trim().to_string();
            line_buf.drain(..=newline_pos);
            if line.is_empty() {
                continue;
            }

            if let Ok(parsed) = serde_json::from_str::<Value>(&line) {
                if let Some(err) = parsed.get("error").and_then(|v| v.as_str()) {
                    state.clear_cancel_if_same(&cancel);
                    return Err(format!("Ollama error: {err}"));
                }

                if let Some(msg) = parsed.get("message") {
                    if let Some(r) = msg.get("role").and_then(|v| v.as_str()) {
                        if !r.is_empty() {
                            role = r.to_string();
                        }
                    }

                    if let Some(t) = msg.get("thinking").and_then(|v| v.as_str()) {
                        if !t.is_empty() {
                            thinking.push_str(t);
                            let _ = app.emit("thinking_chunk", json!({ "content": t }));
                        }
                    }

                    if let Some(c) = msg.get("content").and_then(|v| v.as_str()) {
                        if !c.is_empty() {
                            content.push_str(c);
                            let _ = app.emit("chunk", json!({ "content": c }));
                        }
                    }

                    if let Some(calls) = msg.get("tool_calls").and_then(|v| v.as_array()) {
                        for call in calls {
                            tool_calls.push(call.clone());
                        }
                    }
                }
            }
        }
    }

    let tail = line_buf.trim();
    if !tail.is_empty() {
        if let Ok(parsed) = serde_json::from_str::<Value>(tail) {
            if let Some(msg) = parsed.get("message") {
                if let Some(t) = msg.get("thinking").and_then(|v| v.as_str()) {
                    if !t.is_empty() {
                        thinking.push_str(t);
                        let _ = app.emit("thinking_chunk", json!({ "content": t }));
                    }
                }
                if let Some(c) = msg.get("content").and_then(|v| v.as_str()) {
                    if !c.is_empty() {
                        content.push_str(c);
                        let _ = app.emit("chunk", json!({ "content": c }));
                    }
                }
                if let Some(calls) = msg.get("tool_calls").and_then(|v| v.as_array()) {
                    for call in calls {
                        tool_calls.push(call.clone());
                    }
                }
            }
        }
    }

    state.clear_cancel_if_same(&cancel);

    Ok(ChatReply {
        role,
        content,
        thinking,
        tool_calls,
    })
}

fn has_configured_updater_pubkey(app: &AppHandle) -> bool {
    let raw = app
        .config()
        .plugins
        .0
        .get("updater")
        .and_then(|u| u.get("pubkey"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim();
    !raw.is_empty() && raw != PLACEHOLDER_PUBKEY
}

async fn check_and_download_update_once(app: &AppHandle) -> bool {
    if let Some(state) = app.try_state::<AppState>() {
        if state.has_pending_update() {
            return true;
        }
    }

    if !has_configured_updater_pubkey(app) {
        eprintln!("[updater] Skipping update check: pubkey placeholder is not configured yet.");
        return false;
    }

    let updater = match app.updater() {
        Ok(u) => u,
        Err(e) => {
            eprintln!("[updater] Could not initialize updater: {e}");
            return false;
        }
    };

    match updater.check().await {
        Ok(Some(update)) => {
            let _ = app.emit(
                "update_status",
                "Update available — downloading in background…",
            );
            match update.download(|_, _| {}, || {}).await {
                Ok(bytes) => {
                    if let Some(state) = app.try_state::<AppState>() {
                        if let Ok(mut guard) = state.pending_update.lock() {
                            *guard = Some((update, bytes));
                        }
                    }
                    let _ = app.emit(
                        "update_status",
                        "Update downloaded — it will install when you close the app.",
                    );
                    true
                }
                Err(e) => {
                    eprintln!("[updater] Background download failed: {e}");
                    false
                }
            }
        }
        Ok(None) => false,
        Err(e) => {
            eprintln!("[updater] Update check failed: {e}");
            false
        }
    }
}

#[cfg(not(debug_assertions))]
async fn update_check_loop(app: AppHandle) {
    loop {
        if check_and_download_update_once(&app).await {
            // Update is downloaded and queued for install on exit; stop polling
            break;
        }
        tokio::time::sleep(Duration::from_secs(2 * 60 * 60)).await;
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let app = tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_notification::init())
        .manage(AppState::new())
        .manage(tools::WorkspaceState::new())
        .setup(|app| {
            #[cfg(not(debug_assertions))]
            {
                let handle = app.handle().clone();
                tauri::async_runtime::spawn(update_check_loop(handle));
            }
            #[cfg(debug_assertions)]
            {
                let _ = app;
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            setup,
            chat,
            stop,
            notify_done,
            tools::pick_project_folder,
            tools::get_project_folder,
            tools::reset_project_folder,
            tools::get_system_info,
            tools::check_toolchains,
            tools::run_command,
            tools::run_file,
            tools::fs_list,
            tools::fs_read,
            tools::fs_edit,
            tools::fs_write,
            tools::fs_write_binary,
            tools::generate_image,
            tools::fs_delete,
            tools::fs_search,
        ])
        .build(tauri::generate_context!())
        .expect("error while building Code Agent Tauri application");

    app.run(|app_handle, event| {
        if matches!(event, RunEvent::ExitRequested { .. } | RunEvent::Exit) {
            if let Some(state) = app_handle.try_state::<AppState>() {
                state.stop_active();
                state.engine.shutdown();
                state.install_pending_update_once();
            }
        }
    });
}
