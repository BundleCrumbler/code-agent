mod engine;
mod tools;

use engine::{Engine, SetupInfo};
use futures_util::StreamExt;
use serde::Serialize;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tauri::{AppHandle, Emitter, Manager, RunEvent, State};
use tokio::sync::Notify;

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
}

impl AppState {
    fn new() -> Self {
        Self {
            engine: Arc::new(Engine::new()),
            active_cancel: Mutex::new(None),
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
}

#[derive(Debug, Serialize)]
pub struct ChatReply {
    pub role: String,
    pub content: String,
    pub thinking: String,
    pub tool_calls: Vec<Value>,
}

#[tauri::command]
async fn setup(app: AppHandle, state: State<'_, AppState>) -> Result<SetupInfo, String> {
    state.engine.ensure_ready(&app).await
}

#[tauri::command]
async fn stop(state: State<'_, AppState>) -> Result<(), String> {
    state.stop_active();
    Ok(())
}

#[tauri::command]
async fn chat(
    app: AppHandle,
    state: State<'_, AppState>,
    messages: Vec<Value>,
    tools: Option<Vec<Value>>,
    think: Option<bool>,
    options: Option<Value>,
) -> Result<ChatReply, String> {
    let info = match state.engine.current_info() {
        Some(existing) => existing,
        None => state.engine.ensure_ready(&app).await?,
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
                        }
                    }

                    if let Some(c) = msg.get("content").and_then(|v| v.as_str()) {
                        if !c.is_empty() {
                            content.push_str(c);
                            let _ = app.emit("chat-chunk", json!({ "content": c }));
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

    state.clear_cancel_if_same(&cancel);

    Ok(ChatReply {
        role,
        content,
        thinking,
        tool_calls,
    })
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let app = tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .manage(AppState::new())
        .invoke_handler(tauri::generate_handler![
            setup,
            chat,
            stop,
            tools::check_toolchains,
            tools::run_command,
            tools::run_file,
            tools::fs_list,
            tools::fs_read,
            tools::fs_write,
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
            }
        }
    });
}
