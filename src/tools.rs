use crate::assets::{build_procedural_obj, decode_base64, render_pixel_art_png, validate_svg};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::Sender;
use std::thread;
use std::time::{Duration, Instant};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

const MAX_READ_BYTES: u64 = 512 * 1024;
const MAX_OUTPUT_CHARS: usize = 16_000;

/// Binary-safe snapshot of a file's state before the first edit in a turn.
#[derive(Debug, Clone)]
pub enum FileBackup {
    Existed(Vec<u8>),
    DidNotExist,
}

#[derive(Debug, Default, Clone)]
pub struct UndoSnapshot {
    entries: HashMap<String, FileBackup>,
}

impl UndoSnapshot {
    pub fn record(&mut self, root: &Path, rel_path: &str) {
        let key = rel_path.trim().replace('\\', "/");
        if key.is_empty() || self.entries.contains_key(&key) {
            return;
        }
        if let Ok(target) = resolve_safe_path(root, &key) {
            if let Ok(bytes) = fs::read(&target) {
                self.entries.insert(key, FileBackup::Existed(bytes));
            } else {
                self.entries.insert(key, FileBackup::DidNotExist);
            }
        }
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn restore_all(&self, root: &Path) -> (usize, usize) {
        let mut restored = 0usize;
        let mut removed = 0usize;
        for (rel, backup) in &self.entries {
            let Ok(target) = resolve_safe_path(root, rel) else {
                continue;
            };
            match backup {
                FileBackup::Existed(bytes) => {
                    if let Some(parent) = target.parent() {
                        let _ = fs::create_dir_all(parent);
                    }
                    if fs::write(&target, bytes).is_ok() {
                        restored += 1;
                    }
                }
                FileBackup::DidNotExist => {
                    if target.exists() && fs::remove_file(&target).is_ok() {
                        removed += 1;
                    }
                }
            }
        }
        (restored, removed)
    }
}

pub fn resolve_safe_path(root: &Path, rel: &str) -> Result<PathBuf, String> {
    let trimmed = rel.trim().replace('\\', "/");
    if trimmed.is_empty() {
        return Err("Path cannot be empty.".to_string());
    }
    let mut clean = PathBuf::new();
    for comp in Path::new(&trimmed).components() {
        match comp {
            Component::Normal(part) => clean.push(part),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(format!("Unsafe path rejected (outside workspace): {rel}"));
            }
        }
    }
    if clean.as_os_str().is_empty() {
        return Err("Path cannot resolve to workspace root.".to_string());
    }
    Ok(root.join(clean))
}

fn collect_files(root: &Path, dir: &Path, out: &mut Vec<String>, limit: usize) {
    if out.len() >= limit {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.filter_map(|e| e.ok().map(|x| x.path())).collect();
    paths.sort();
    for path in paths {
        if out.len() >= limit {
            break;
        }
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if matches!(name, ".git" | "target" | "node_modules" | "__pycache__") {
            continue;
        }
        if path.is_dir() {
            collect_files(root, &path, out, limit);
        } else if let Ok(rel) = path.strip_prefix(root) {
            out.push(rel.to_string_lossy().replace('\\', "/"));
        }
    }
}

pub fn list_workspace_files(root: &Path, subdir: Option<&str>, limit: usize) -> Result<Vec<String>, String> {
    let start = match subdir.map(str::trim).filter(|s| !s.is_empty()) {
        Some(s) => resolve_safe_path(root, s)?,
        None => root.to_path_buf(),
    };
    let mut out = Vec::new();
    if start.is_dir() {
        collect_files(root, &start, &mut out, limit);
    }
    Ok(out)
}

pub fn build_disk_tree_summary(root: &Path) -> String {
    let Ok(files) = list_workspace_files(root, None, 41) else {
        return String::new();
    };
    if files.is_empty() {
        return String::new();
    }
    let mut lines: Vec<String> = files.iter().take(40).map(|f| format!("- {f}")).collect();
    if files.len() > 40 {
        lines.push("- ... (more files)".to_string());
    }
    format!("Disk workspace files:\n{}", lines.join("\n"))
}

pub fn is_risky_tool(name: &str) -> bool {
    matches!(name, "workspace_delete" | "run_command")
}

pub fn core_tool_schemas() -> Vec<Value> {
    vec![
        json!({
            "type": "function",
            "function": {
                "name": "workspace_list",
                "description": "List files in the disk workspace.",
                "parameters": {
                    "type": "object",
                    "properties": { "subdir": { "type": "string" } },
                    "required": []
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "workspace_read",
                "description": "Read a UTF-8 file from the workspace.",
                "parameters": {
                    "type": "object",
                    "properties": { "path": { "type": "string" } },
                    "required": ["path"]
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "workspace_write",
                "description": "Create or overwrite a file in the workspace.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" },
                        "content": { "type": "string" }
                    },
                    "required": ["path", "content"]
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "workspace_edit",
                "description": "Replace a unique text snippet inside a workspace file.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" },
                        "old_text": { "type": "string" },
                        "new_text": { "type": "string" }
                    },
                    "required": ["path", "old_text", "new_text"]
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "workspace_delete",
                "description": "Delete a file or directory in the workspace.",
                "parameters": {
                    "type": "object",
                    "properties": { "path": { "type": "string" } },
                    "required": ["path"]
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "fs_write_binary",
                "description": "Write decoded base64 bytes to a file in the workspace.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" },
                        "base64_data": { "type": "string" }
                    },
                    "required": ["path", "base64_data"]
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "run_command",
                "description": "Run a shell command in the workspace (default 30s timeout).",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "command": { "type": "string" },
                        "timeout_secs": { "type": "number" }
                    },
                    "required": ["command"]
                }
            }
        }),
    ]
}

pub fn asset_tool_schemas() -> Vec<Value> {
    vec![
        json!({
            "type": "function",
            "function": {
                "name": "generate_svg",
                "description": "Create a crisp SVG vector icon/logo/graphic in the workspace.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" },
                        "svg": { "type": "string" }
                    },
                    "required": ["path", "svg"]
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "generate_pixel_art",
                "description": "Render a pixelated PNG sprite/tileset from palette + equal-length rows.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" },
                        "palette": { "type": "object" },
                        "rows": { "type": "array", "items": { "type": "string" } },
                        "scale": { "type": "number" }
                    },
                    "required": ["path", "palette", "rows"]
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "generate_3d_obj",
                "description": "Generate a Wavefront .obj 3D mesh (primitives array or raw obj text).",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" },
                        "primitives": { "type": "array", "items": { "type": "object" } },
                        "obj": { "type": "string" }
                    },
                    "required": ["path"]
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "generate_image",
                "description": "Optional local Stable Diffusion image generator (requires Image API URL in Settings).",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" },
                        "prompt": { "type": "string" },
                        "width": { "type": "number" },
                        "height": { "type": "number" },
                        "negative_prompt": { "type": "string" }
                    },
                    "required": ["path", "prompt"]
                }
            }
        }),
    ]
}

fn run_streaming_command(
    root: &Path,
    command: &str,
    timeout_secs: u64,
    term_tx: Option<&Sender<String>>,
) -> Result<String, String> {
    let mut cmd = if cfg!(windows) {
        let mut c = Command::new("cmd");
        c.args(["/C", command]);
        c
    } else {
        let mut c = Command::new("sh");
        c.args(["-c", command]);
        c
    };

    cmd.current_dir(root)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);

    if let Some(tx) = term_tx {
        let _ = tx.send(format!("$ {command}"));
    }

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("Failed to spawn command: {e}"))?;

    let (line_tx, line_rx) = std::sync::mpsc::channel::<String>();
    if let Some(stdout) = child.stdout.take() {
        let tx = line_tx.clone();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                let _ = tx.send(line);
            }
        });
    }
    if let Some(stderr) = child.stderr.take() {
        let tx = line_tx.clone();
        thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                let _ = tx.send(line);
            }
        });
    }
    drop(line_tx);

    let deadline = Instant::now() + Duration::from_secs(timeout_secs.clamp(1, 300));
    let mut output = String::new();
    let mut timed_out = false;

    let exit_code = loop {
        while let Ok(line) = line_rx.try_recv() {
            if let Some(tx) = term_tx {
                let _ = tx.send(line.clone());
            }
            if output.len() < MAX_OUTPUT_CHARS {
                output.push_str(&line);
                output.push('\n');
            }
        }
        if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
            break status.code().unwrap_or(-1);
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            timed_out = true;
            break -1;
        }
        thread::sleep(Duration::from_millis(25));
    };

    while let Ok(line) = line_rx.try_recv() {
        if let Some(tx) = term_tx {
            let _ = tx.send(line.clone());
        }
        if output.len() < MAX_OUTPUT_CHARS {
            output.push_str(&line);
            output.push('\n');
        }
    }

    if timed_out {
        Ok(format!("Command timed out after {timeout_secs}s.\n{output}"))
    } else {
        Ok(format!("exit_code={exit_code}\n{output}"))
    }
}

pub fn execute_tool(
    root: &Path,
    name: &str,
    args: &Value,
    image_api_url: &str,
    snapshot: &mut UndoSnapshot,
    term_tx: Option<&Sender<String>>,
) -> Result<String, String> {
    let get_str = |k: &str| args.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();

    match name {
        "workspace_list" => {
            let sub = args.get("subdir").and_then(|v| v.as_str());
            let files = list_workspace_files(root, sub, 200)?;
            Ok(serde_json::to_string(&files).unwrap_or_else(|_| "[]".to_string()))
        }
        "workspace_read" => {
            let rel = get_str("path");
            let target = resolve_safe_path(root, &rel)?;
            let meta = fs::metadata(&target).map_err(|e| format!("Could not stat {rel}: {e}"))?;
            if meta.len() > MAX_READ_BYTES {
                return Err(format!("File {rel} exceeds max read size ({MAX_READ_BYTES} bytes)."));
            }
            fs::read_to_string(&target).map_err(|e| format!("Could not read {rel}: {e}"))
        }
        "workspace_write" => {
            let rel = get_str("path");
            let content = get_str("content");
            let target = resolve_safe_path(root, &rel)?;
            snapshot.record(root, &rel);
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)
                    .map_err(|e| format!("Could not create parent directory: {e}"))?;
            }
            fs::write(&target, content).map_err(|e| format!("Could not write {rel}: {e}"))?;
            Ok(format!("Saved {rel}"))
        }
        "workspace_edit" => {
            let rel = get_str("path");
            let old_text = get_str("old_text");
            let new_text = get_str("new_text");
            if old_text.is_empty() {
                return Err("old_text cannot be empty.".to_string());
            }
            let target = resolve_safe_path(root, &rel)?;
            let current = fs::read_to_string(&target)
                .map_err(|e| format!("Could not read {rel}: {e}"))?;
            let matches = current.matches(&old_text).count();
            if matches == 0 {
                return Err(format!("old_text was not found in {rel}."));
            }
            if matches > 1 {
                return Err(format!(
                    "old_text matched {matches} times in {rel}; include more context."
                ));
            }
            snapshot.record(root, &rel);
            let updated = current.replacen(&old_text, &new_text, 1);
            fs::write(&target, updated).map_err(|e| format!("Could not write {rel}: {e}"))?;
            Ok(format!("Edited {rel}"))
        }
        "workspace_delete" => {
            let rel = get_str("path");
            let target = resolve_safe_path(root, &rel)?;
            if !target.exists() {
                return Err(format!("Path does not exist: {rel}"));
            }
            if target.is_dir() {
                fs::remove_dir_all(&target).map_err(|e| format!("Delete dir failed: {e}"))?;
            } else {
                snapshot.record(root, &rel);
                fs::remove_file(&target).map_err(|e| format!("Delete file failed: {e}"))?;
            }
            Ok(format!("Deleted {rel}"))
        }
        "fs_write_binary" => {
            let rel = get_str("path");
            let b64 = get_str("base64_data");
            let target = resolve_safe_path(root, &rel)?;
            let bytes = decode_base64(&b64)?;
            if bytes.is_empty() {
                return Err("Decoded binary data is empty.".to_string());
            }
            snapshot.record(root, &rel);
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)
                    .map_err(|e| format!("Could not create parent directory: {e}"))?;
            }
            fs::write(&target, &bytes).map_err(|e| format!("Could not write {rel}: {e}"))?;
            Ok(format!("Saved {rel} ({} bytes)", bytes.len()))
        }
        "run_command" => {
            let command = get_str("command");
            if command.trim().is_empty() {
                return Err("command cannot be empty.".to_string());
            }
            let timeout = args
                .get("timeout_secs")
                .and_then(|v| v.as_u64())
                .unwrap_or(30);
            run_streaming_command(root, &command, timeout, term_tx)
        }
        "generate_svg" => {
            let rel = get_str("path");
            let svg = validate_svg(&get_str("svg"))?;
            let target = resolve_safe_path(root, &rel)?;
            snapshot.record(root, &rel);
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)
                    .map_err(|e| format!("Could not create parent directory: {e}"))?;
            }
            fs::write(&target, &svg).map_err(|e| format!("Could not write {rel}: {e}"))?;
            Ok(format!("Saved SVG asset to {rel} ({} bytes)", svg.len()))
        }
        "generate_pixel_art" => {
            let rel = get_str("path");
            let target = resolve_safe_path(root, &rel)?;
            let mut palette = HashMap::new();
            if let Some(obj) = args.get("palette").and_then(|v| v.as_object()) {
                for (k, v) in obj {
                    if let Some(s) = v.as_str() {
                        palette.insert(k.clone(), s.to_string());
                    }
                }
            }
            let rows: Vec<String> = args
                .get("rows")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().map(|s| s.to_string()))
                        .collect()
                })
                .unwrap_or_default();
            let scale = args.get("scale").and_then(|v| v.as_u64()).unwrap_or(8) as u32;
            let (png, w, h) = render_pixel_art_png(&palette, &rows, scale)?;
            snapshot.record(root, &rel);
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)
                    .map_err(|e| format!("Could not create parent directory: {e}"))?;
            }
            fs::write(&target, &png).map_err(|e| format!("Could not write {rel}: {e}"))?;
            Ok(format!("Saved pixel art PNG to {rel} ({w}x{h}px, {} bytes)", png.len()))
        }
        "generate_3d_obj" => {
            let rel = get_str("path");
            let target = resolve_safe_path(root, &rel)?;
            let raw_obj = get_str("obj");
            let obj_text = if !raw_obj.trim().is_empty() {
                raw_obj
            } else {
                let prims = args
                    .get("primitives")
                    .and_then(|v| v.as_array())
                    .ok_or_else(|| "Provide either a non-empty primitives array or raw obj text.".to_string())?;
                if prims.is_empty() {
                    return Err("primitives array cannot be empty.".to_string());
                }
                build_procedural_obj(prims)
            };
            snapshot.record(root, &rel);
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)
                    .map_err(|e| format!("Could not create parent directory: {e}"))?;
            }
            fs::write(&target, &obj_text).map_err(|e| format!("Could not write {rel}: {e}"))?;
            Ok(format!("Saved 3D OBJ mesh to {rel} ({} bytes)", obj_text.len()))
        }
        "generate_image" => {
            let base = image_api_url.trim().trim_end_matches('/');
            if base.is_empty() {
                return Ok(
                    "Local Image API URL is not configured in Settings. Use generate_svg or generate_pixel_art instead."
                        .to_string(),
                );
            }
            if !base.starts_with("http://") && !base.starts_with("https://") {
                return Err("Image API URL must start with http:// or https://".to_string());
            }
            let rel = get_str("path");
            // Fixed bug from Tauri version: validate path BEFORE making the slow HTTP request.
            let target = resolve_safe_path(root, &rel)?;
            let prompt = get_str("prompt");
            let w = args.get("width").and_then(|v| v.as_u64()).unwrap_or(512).clamp(64, 2048);
            let h = args.get("height").and_then(|v| v.as_u64()).unwrap_or(512).clamp(64, 2048);
            let neg = get_str("negative_prompt");
            let payload = json!({
                "prompt": prompt,
                "negative_prompt": neg,
                "width": w,
                "height": h,
                "steps": 20
            });
            let client = reqwest::blocking::Client::builder()
                .timeout(Duration::from_secs(120))
                .build()
                .map_err(|e| format!("HTTP client error: {e}"))?;
            let endpoint = format!("{base}/sdapi/v1/txt2img");
            let resp = client
                .post(&endpoint)
                .json(&payload)
                .send()
                .map_err(|e| format!("Could not reach Image API at {endpoint}: {e}"))?;
            if !resp.status().is_success() {
                return Err(format!("Image API returned HTTP {}", resp.status()));
            }
            let body: Value = resp.json().map_err(|e| format!("Invalid JSON: {e}"))?;
            let b64 = body
                .get("images")
                .and_then(|v| v.as_array())
                .and_then(|a| a.first())
                .and_then(|v| v.as_str())
                .ok_or_else(|| "Image API response missing images[0].".to_string())?;
            let bytes = decode_base64(b64)?;
            snapshot.record(root, &rel);
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)
                    .map_err(|e| format!("Could not create parent directory: {e}"))?;
            }
            fs::write(&target, &bytes).map_err(|e| format!("Could not save image: {e}"))?;
            Ok(format!("Saved generated image to {rel} ({} bytes)", bytes.len()))
        }
        _ => Err(format!("Unknown tool: {name}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("code_helper_test_{label}_{nanos}"));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn path_traversal_blocked() {
        let root = temp_dir("trav");
        assert!(resolve_safe_path(&root, "../evil.txt").is_err());
        assert!(resolve_safe_path(&root, "/etc/passwd").is_err());
        assert!(resolve_safe_path(&root, "src/main.rs").is_ok());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn workspace_edit_and_binary_undo_work() {
        let root = temp_dir("edit_undo");
        let mut snap = UndoSnapshot::default();

        execute_tool(
            &root,
            "workspace_write",
            &json!({ "path": "hello.py", "content": "print('a')\n" }),
            "",
            &mut snap,
            None,
        )
        .unwrap();

        execute_tool(
            &root,
            "workspace_edit",
            &json!({ "path": "hello.py", "old_text": "'a'", "new_text": "'b'" }),
            "",
            &mut snap,
            None,
        )
        .unwrap();

        assert_eq!(fs::read_to_string(root.join("hello.py")).unwrap(), "print('b')\n");

        // Binary pixel art write + undo removes the newly created PNG
        execute_tool(
            &root,
            "generate_pixel_art",
            &json!({ "path": "sprite.png", "palette": { "#": "#c08a70" }, "rows": ["#.", ".#"], "scale": 2 }),
            "",
            &mut snap,
            None,
        )
        .unwrap();
        assert!(root.join("sprite.png").exists());

        let (restored, removed) = snap.restore_all(&root);
        assert_eq!((restored, removed), (0, 2));
        assert!(!root.join("hello.py").exists());
        assert!(!root.join("sprite.png").exists());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn generate_image_validates_path_before_http() {
        let root = temp_dir("img_path");
        let mut snap = UndoSnapshot::default();
        let res = execute_tool(
            &root,
            "generate_image",
            &json!({ "path": "../escape.png", "prompt": "cat" }),
            "http://127.0.0.1:9999",
            &mut snap,
            None,
        );
        assert!(res.is_err());
        assert!(res.unwrap_err().contains("Unsafe path"));
        let _ = fs::remove_dir_all(&root);
    }
}
