use futures_util::StreamExt;
use reqwest::Client;
use serde::Serialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};
use tokio::io::AsyncWriteExt;

const OLLAMA_URLS: [&str; 2] = ["http://127.0.0.1:11434", "http://127.0.0.1:11435"];
const MANAGED_HOST: &str = "127.0.0.1:11435";
const MANAGED_URL: &str = "http://127.0.0.1:11435";
const OLLAMA_ZIP_URL: &str =
    "https://github.com/ollama/ollama/releases/download/v0.40.21/ollama-windows-amd64.zip";
const OLLAMA_ZIP_SHA256: &str =
    "fa72024c5efea1161a595d09838e045f2a100feb8ab0c01f4d5b3c9d92c64130";
const DEFAULT_MODEL: &str = "mimo-v2.6:9b";
const CONFIRM_TEXT: &str = "First-time setup downloads the AI engine and model, about 8.3 GB. Keep at least 15 GB of disk space free.";

#[cfg(target_os = "windows")]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Clone, Serialize)]
pub struct SetupInfo {
    pub url: String,
    pub model: String,
}

struct Inner {
    base_url: Option<String>,
    model: String,
    child: Option<Child>,
}

pub struct Engine {
    inner: Mutex<Inner>,
    client: Client,
    setup_lock: tokio::sync::Mutex<()>,
}

impl Engine {
    pub fn new() -> Self {
        let model = std::env::var("OLLAMA_MODEL")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| DEFAULT_MODEL.to_string());

        let client = Client::builder()
            .user_agent("CodeAgent/1.1")
            .build()
            .unwrap_or_else(|_| Client::new());

        Self {
            inner: Mutex::new(Inner {
                base_url: None,
                model,
                child: None,
            }),
            client,
            setup_lock: tokio::sync::Mutex::new(()),
        }
    }

    pub fn client(&self) -> &Client {
        &self.client
    }

    pub fn current_info(&self) -> Option<SetupInfo> {
        let guard = self.inner.lock().ok()?;
        guard.base_url.as_ref().map(|url| SetupInfo {
            url: url.clone(),
            model: guard.model.clone(),
        })
    }

    fn emit_status(app: &AppHandle, msg: impl Into<String>) {
        let _ = app.emit("setup-status", msg.into());
    }

    pub async fn ensure_ready(
        &self,
        app: &AppHandle,
        model_override: Option<String>,
    ) -> Result<SetupInfo, String> {
        let _setup_guard = self.setup_lock.lock().await;

        let model = {
            let mut guard = self
                .inner
                .lock()
                .map_err(|_| "Engine state lock poisoned".to_string())?;
            if let Some(m) = model_override
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
            {
                guard.model = m;
            }
            guard.model.clone()
        };

        Self::emit_status(app, "Checking local AI engine...");

        // 1. Check already-running Ollama instances (11434 then 11435)
        let mut active_url = self.detect_running().await;

        // 2. If neither is running, install (if needed) and spawn managed Ollama on 11435
        if active_url.is_none() {
            let install_dir = self.ollama_dir(app)?;
            let ready_marker = install_dir.join("ready");
            let exe_path = install_dir.join("ollama.exe");

            if !ready_marker.exists() || !exe_path.exists() {
                let confirmed = confirm_first_time_setup(app).await;
                if !confirmed {
                    let msg = "Setup problem: First-time setup was canceled. Click to retry.";
                    Self::emit_status(app, msg);
                    return Err(msg.to_string());
                }

                self.install_ollama(app, &install_dir, &ready_marker).await?;
            }

            if !exe_path.exists() {
                let msg = format!(
                    "Setup problem: ollama.exe not found at {}. Click to retry.",
                    exe_path.display()
                );
                Self::emit_status(app, &msg);
                return Err(msg);
            }

            self.spawn_managed_ollama(&exe_path)?;
            Self::emit_status(app, "Starting local AI engine...");
            self.wait_for_server(MANAGED_URL, Duration::from_secs(60))
                .await
                .map_err(|e| {
                    let msg = format!("Setup problem: {e}. Click to retry.");
                    Self::emit_status(app, msg.clone());
                    msg
                })?;

            active_url = Some(MANAGED_URL.to_string());
        }

        let base_url = active_url.ok_or_else(|| {
            let msg = "Setup problem: Could not connect to local AI engine. Click to retry.";
            Self::emit_status(app, msg);
            msg.to_string()
        })?;

        // 3. Ensure requested model is present locally
        self.ensure_model(app, &base_url, &model).await.map_err(|e| {
            let msg = format!("Setup problem: {e}. Click to retry.");
            Self::emit_status(app, msg.clone());
            msg
        })?;

        if let Ok(mut guard) = self.inner.lock() {
            guard.base_url = Some(base_url.clone());
            guard.model = model.clone();
        }

        Self::emit_status(app, "Ready");
        Ok(SetupInfo {
            url: base_url,
            model,
        })
    }

    async fn detect_running(&self) -> Option<String> {
        for url in OLLAMA_URLS {
            if self.ping(url).await {
                return Some(url.to_string());
            }
        }
        None
    }

    async fn ping(&self, base_url: &str) -> bool {
        let endpoint = format!("{base_url}/api/version");
        match self
            .client
            .get(endpoint)
            .timeout(Duration::from_secs(2))
            .send()
            .await
        {
            Ok(resp) => resp.status().is_success(),
            Err(_) => false,
        }
    }

    fn ollama_dir(&self, app: &AppHandle) -> Result<PathBuf, String> {
        let base = app
            .path()
            .app_local_data_dir()
            .map_err(|e| format!("Setup problem: Could not resolve app data directory ({e})"))?;
        Ok(base.join("ollama"))
    }

    async fn install_ollama(
        &self,
        app: &AppHandle,
        install_dir: &Path,
        ready_marker: &Path,
    ) -> Result<(), String> {
        tokio::fs::create_dir_all(install_dir)
            .await
            .map_err(|e| format!("Setup problem: Could not create directory ({e})"))?;

        let zip_path = install_dir.join("ollama-windows-amd64.zip");
        Self::emit_status(app, "Downloading AI engine (0%)...");

        let resp = self
            .client
            .get(OLLAMA_ZIP_URL)
            .send()
            .await
            .map_err(|e| format!("Setup problem: Download failed ({e})"))?;

        if !resp.status().is_success() {
            return Err(format!(
                "Setup problem: Download returned HTTP {}",
                resp.status()
            ));
        }

        let total = resp.content_length().unwrap_or(0);
        let mut downloaded: u64 = 0;
        let mut hasher = Sha256::new();
        let mut file = tokio::fs::File::create(&zip_path)
            .await
            .map_err(|e| format!("Setup problem: Could not create zip file ({e})"))?;

        let mut stream = resp.bytes_stream();
        let mut last_emit = Instant::now();

        while let Some(chunk_res) = stream.next().await {
            let chunk = chunk_res
                .map_err(|e| format!("Setup problem: Download interrupted ({e})"))?;
            file.write_all(&chunk)
                .await
                .map_err(|e| format!("Setup problem: Disk write failed ({e})"))?;
            hasher.update(&chunk);
            downloaded += chunk.len() as u64;

            if last_emit.elapsed() >= Duration::from_millis(250) {
                if total > 0 {
                    let pct = (downloaded as f64 / total as f64 * 100.0).min(100.0);
                    Self::emit_status(
                        app,
                        format!(
                            "Downloading AI engine ({pct:.0}% · {:.0}/{:.0} MB)...",
                            downloaded as f64 / 1_048_576.0,
                            total as f64 / 1_048_576.0
                        ),
                    );
                } else {
                    Self::emit_status(
                        app,
                        format!(
                            "Downloading AI engine ({:.0} MB)...",
                            downloaded as f64 / 1_048_576.0
                        ),
                    );
                }
                last_emit = Instant::now();
            }
        }

        file.flush()
            .await
            .map_err(|e| format!("Setup problem: Disk flush failed ({e})"))?;
        drop(file);

        Self::emit_status(app, "Verifying AI engine checksum...");
        let actual_hash = hex::encode(hasher.finalize());
        if !actual_hash.eq_ignore_ascii_case(OLLAMA_ZIP_SHA256) {
            let _ = tokio::fs::remove_file(&zip_path).await;
            return Err(format!(
                "Setup problem: SHA256 mismatch (expected {OLLAMA_ZIP_SHA256}, got {actual_hash})."
            ));
        }

        Self::emit_status(app, "Unpacking AI engine...");
        let zip_clone = zip_path.clone();
        let dir_clone = install_dir.to_path_buf();
        let tar_status =
            tokio::task::spawn_blocking(move || extract_with_system_tar(&zip_clone, &dir_clone))
                .await
                .map_err(|e| format!("Setup problem: Extract task failed ({e})"))??;

        let _ = tokio::fs::remove_file(&zip_path).await;

        if !tar_status {
            return Err("Setup problem: tar.exe extraction failed.".to_string());
        }

        tokio::fs::write(ready_marker, b"ready")
            .await
            .map_err(|e| format!("Setup problem: Could not write ready marker ({e})"))?;

        Ok(())
    }

    fn spawn_managed_ollama(&self, exe_path: &Path) -> Result<(), String> {
        let mut guard = self
            .inner
            .lock()
            .map_err(|_| "Engine state lock poisoned".to_string())?;

        if let Some(mut old) = guard.child.take() {
            let _ = old.kill();
            let _ = old.wait();
        }

        let mut cmd = Command::new(exe_path);
        cmd.arg("serve")
            .env("OLLAMA_HOST", MANAGED_HOST)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());

        #[cfg(target_os = "windows")]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }

        let child = cmd
            .spawn()
            .map_err(|e| format!("Setup problem: Failed to start ollama.exe ({e})"))?;

        guard.child = Some(child);
        Ok(())
    }

    async fn wait_for_server(&self, base_url: &str, timeout: Duration) -> Result<(), String> {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if self.ping(base_url).await {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        Err("Timed out waiting 60s for local AI engine to start".to_string())
    }

    async fn ensure_model(
        &self,
        app: &AppHandle,
        base_url: &str,
        model: &str,
    ) -> Result<(), String> {
        Self::emit_status(app, format!("Checking model {model}..."));

        let show_resp = self
            .client
            .post(format!("{base_url}/api/show"))
            .json(&json!({ "model": model }))
            .timeout(Duration::from_secs(10))
            .send()
            .await;

        if let Ok(resp) = show_resp {
            if resp.status().is_success() {
                return Ok(());
            }
        }

        Self::emit_status(app, format!("Downloading model {model}..."));
        let pull_resp = self
            .client
            .post(format!("{base_url}/api/pull"))
            .json(&json!({ "model": model, "stream": true }))
            .send()
            .await
            .map_err(|e| format!("Failed to start model pull ({e})"))?;

        if !pull_resp.status().is_success() {
            return Err(format!("Model pull returned HTTP {}", pull_resp.status()));
        }

        let mut stream = pull_resp.bytes_stream();
        let mut buf = String::new();
        let mut last_emit = Instant::now();

        while let Some(chunk_res) = stream.next().await {
            let chunk = chunk_res.map_err(|e| format!("Model pull interrupted ({e})"))?;
            buf.push_str(&String::from_utf8_lossy(&chunk));

            while let Some(pos) = buf.find('\n') {
                let line = buf[..pos].trim().to_string();
                buf.drain(..=pos);
                if line.is_empty() {
                    continue;
                }
                if let Ok(val) = serde_json::from_str::<Value>(&line) {
                    if let Some(err) = val.get("error").and_then(|v| v.as_str()) {
                        return Err(format!("Model pull error: {err}"));
                    }
                    let status = val.get("status").and_then(|v| v.as_str()).unwrap_or("Pulling");
                    let completed = val.get("completed").and_then(|v| v.as_u64()).unwrap_or(0);
                    let total = val.get("total").and_then(|v| v.as_u64()).unwrap_or(0);

                    if last_emit.elapsed() >= Duration::from_millis(200) || status == "success" {
                        if total > 0 {
                            let pct = (completed as f64 / total as f64 * 100.0).min(100.0);
                            Self::emit_status(
                                app,
                                format!("Downloading {model} ({pct:.0}% · {status})..."),
                            );
                        } else {
                            Self::emit_status(app, format!("Downloading {model} ({status})..."));
                        }
                        last_emit = Instant::now();
                    }
                }
            }
        }

        Ok(())
    }

    pub fn shutdown(&self) {
        if let Ok(mut guard) = self.inner.lock() {
            if let Some(mut child) = guard.child.take() {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }
}

async fn confirm_first_time_setup(app: &AppHandle) -> bool {
    let (tx, rx) = tokio::sync::oneshot::channel();
    app.dialog()
        .message(CONFIRM_TEXT)
        .title("Code Helper Setup")
        .kind(MessageDialogKind::Info)
        .buttons(MessageDialogButtons::OkCancelCustom(
            "Download".to_string(),
            "Cancel".to_string(),
        ))
        .show(move |answer| {
            let _ = tx.send(answer);
        });

    rx.await.unwrap_or(false)
}

fn extract_with_system_tar(zip_path: &Path, dest_dir: &Path) -> Result<bool, String> {
    let tar_path = if cfg!(target_os = "windows") {
        let sys_root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".to_string());
        PathBuf::from(sys_root).join("System32").join("tar.exe")
    } else {
        PathBuf::from("tar")
    };

    let mut cmd = Command::new(&tar_path);
    cmd.arg("-xf")
        .arg(zip_path)
        .arg("-C")
        .arg(dest_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let status = cmd
        .status()
        .map_err(|e| format!("Setup problem: Failed to run {} ({e})", tar_path.display()))?;

    Ok(status.success())
}
