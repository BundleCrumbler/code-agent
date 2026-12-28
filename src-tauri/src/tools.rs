use serde::Serialize;
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager, State};
use tauri_plugin_dialog::DialogExt;

#[cfg(target_os = "windows")]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

const DEFAULT_TIMEOUT_SECS: u64 = 30;
const MAX_OUTPUT_CHARS: usize = 16_000;
const MAX_READ_BYTES: u64 = 102_400;
const MAX_LIST_ENTRIES: usize = 200;

const SKIP_DIRS: [&str; 5] = ["target", "node_modules", ".git", "bin", "obj"];

pub struct WorkspaceState {
    custom_root: Mutex<Option<PathBuf>>,
}

impl WorkspaceState {
    pub fn new() -> Self {
        Self {
            custom_root: Mutex::new(None),
        }
    }
}

#[derive(Debug, Serialize)]
pub struct ToolchainInfo {
    pub name: String,
    pub available: bool,
    pub version: String,
}

#[derive(Debug, Serialize)]
pub struct CommandResult {
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub output: String,
}

#[derive(Debug, Serialize)]
pub struct RunFileResult {
    pub language: String,
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub compile_output: String,
    pub output: String,
}

#[derive(Debug, Serialize)]
pub struct SearchHit {
    pub path: String,
    pub line: usize,
    pub text: String,
}

#[derive(Debug, Serialize)]
pub struct SystemInfo {
    pub ram_gb: u64,
}

fn default_workspace_root(app: &AppHandle) -> Result<PathBuf, String> {
    let base = app
        .path()
        .app_local_data_dir()
        .map_err(|e| format!("Could not resolve app local data dir: {e}"))?;
    let ws = base.join("workspace");
    if !ws.exists() {
        fs::create_dir_all(&ws).map_err(|e| format!("Could not create workspace dir: {e}"))?;
    }
    Ok(ws)
}

fn workspace_root(app: &AppHandle, ws_state: &WorkspaceState) -> Result<PathBuf, String> {
    if let Ok(guard) = ws_state.custom_root.lock() {
        if let Some(ref p) = *guard {
            if p.is_dir() {
                return Ok(p.clone());
            }
        }
    }
    default_workspace_root(app)
}

fn resolve_safe_path(root: &Path, rel: &str) -> Result<PathBuf, String> {
    let trimmed = rel.trim().replace('\\', "/");
    if trimmed.is_empty() {
        return Err("Path cannot be empty.".to_string());
    }

    let mut clean = PathBuf::new();
    for comp in Path::new(&trimmed).components() {
        match comp {
            Component::Normal(part) => clean.push(part),
            Component::CurDir => {}
            Component::ParentDir => {
                return Err("Path traversal ('..') is not allowed.".to_string());
            }
            Component::RootDir | Component::Prefix(_) => {
                return Err(
                    "Absolute paths are not allowed; use a path relative to the workspace."
                        .to_string(),
                );
            }
        }
    }

    if clean.as_os_str().is_empty() {
        return Err("Invalid workspace path.".to_string());
    }

    let joined = root.join(&clean);

    if joined.exists() {
        let canon_root = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
        let canon_target =
            fs::canonicalize(&joined).map_err(|e| format!("Could not resolve path: {e}"))?;
        if !canon_target.starts_with(&canon_root) {
            return Err("Resolved path escapes the workspace directory.".to_string());
        }
    }

    Ok(joined)
}

fn cap_output(text: &str) -> String {
    if text.chars().count() <= MAX_OUTPUT_CHARS {
        return text.to_string();
    }
    let truncated: String = text.chars().take(MAX_OUTPUT_CHARS).collect();
    format!("{truncated}\n... [output truncated at {MAX_OUTPUT_CHARS} chars]")
}

fn configure_hidden(cmd: &mut Command) {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
}

fn run_streaming_sync(
    app: Option<AppHandle>,
    mut cmd: Command,
    timeout_secs: u64,
    emit_live: bool,
) -> Result<CommandResult, String> {
    configure_hidden(&mut cmd);
    let secs = timeout_secs.clamp(1, 120);

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("Failed to start process: {e}"))?;

    let collected = Arc::new(Mutex::new(String::new()));

    let stdout_handle = child.stdout.take().map(|stdout| {
        let buf = Arc::clone(&collected);
        let app_c = app.clone();
        thread::spawn(move || {
            let reader = BufReader::new(stdout);
            for line_res in reader.lines() {
                let Ok(line) = line_res else {
                    break;
                };
                if emit_live {
                    if let Some(ref handle) = app_c {
                        let _ = handle.emit("cmd_output", &line);
                    }
                }
                if let Ok(mut g) = buf.lock() {
                    if g.chars().count() < MAX_OUTPUT_CHARS + 512 {
                        if !g.is_empty() {
                            g.push('\n');
                        }
                        g.push_str(&line);
                    }
                }
            }
        })
    });

    let stderr_handle = child.stderr.take().map(|stderr| {
        let buf = Arc::clone(&collected);
        let app_c = app.clone();
        thread::spawn(move || {
            let reader = BufReader::new(stderr);
            for line_res in reader.lines() {
                let Ok(line) = line_res else {
                    break;
                };
                if emit_live {
                    if let Some(ref handle) = app_c {
                        let _ = handle.emit("cmd_output", &line);
                    }
                }
                if let Ok(mut g) = buf.lock() {
                    if g.chars().count() < MAX_OUTPUT_CHARS + 512 {
                        if !g.is_empty() {
                            g.push('\n');
                        }
                        g.push_str(&line);
                    }
                }
            }
        })
    });

    let deadline = Instant::now() + Duration::from_secs(secs);
    let mut timed_out = false;
    let exit_code;

    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                exit_code = status.code();
                break;
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    timed_out = true;
                    let _ = child.kill();
                    let _ = child.wait();
                    exit_code = None;
                    break;
                }
                thread::sleep(Duration::from_millis(40));
            }
            Err(e) => {
                return Err(format!("Failed while waiting on process: {e}"));
            }
        }
    }

    if let Some(h) = stdout_handle {
        let _ = h.join();
    }
    if let Some(h) = stderr_handle {
        let _ = h.join();
    }

    let mut out = collected
        .lock()
        .map(|g| g.clone())
        .unwrap_or_default();

    if timed_out {
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(&format!("Command timed out after {secs}s."));
    }

    Ok(CommandResult {
        exit_code,
        timed_out,
        output: cap_output(out.trim_end()),
    })
}

async fn run_streaming(
    app: &AppHandle,
    cmd: Command,
    timeout_secs: u64,
    emit_live: bool,
) -> Result<CommandResult, String> {
    let app_clone = app.clone();
    tokio::task::spawn_blocking(move || {
        run_streaming_sync(Some(app_clone), cmd, timeout_secs, emit_live)
    })
    .await
    .map_err(|e| format!("Process task failed: {e}"))?
}

#[tauri::command]
pub async fn pick_project_folder(
    app: AppHandle,
    ws_state: State<'_, WorkspaceState>,
) -> Result<Option<String>, String> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    app.dialog().file().pick_folder(move |folder| {
        let _ = tx.send(folder);
    });

    let chosen = rx.await.ok().flatten();
    let Some(file_path) = chosen else {
        return Ok(None);
    };

    let path = file_path
        .into_path()
        .map_err(|e| format!("Invalid selected folder path: {e}"))?;
    if !path.is_dir() {
        return Err("Selected path is not a directory.".to_string());
    }

    let path_str = path.to_string_lossy().to_string();
    if let Ok(mut guard) = ws_state.custom_root.lock() {
        *guard = Some(path);
    }
    Ok(Some(path_str))
}

#[tauri::command]
pub async fn get_project_folder(
    app: AppHandle,
    ws_state: State<'_, WorkspaceState>,
) -> Result<String, String> {
    let root = workspace_root(&app, &ws_state)?;
    Ok(root.to_string_lossy().to_string())
}

#[tauri::command]
pub async fn reset_project_folder(
    app: AppHandle,
    ws_state: State<'_, WorkspaceState>,
) -> Result<String, String> {
    if let Ok(mut guard) = ws_state.custom_root.lock() {
        *guard = None;
    }
    let root = default_workspace_root(&app)?;
    Ok(root.to_string_lossy().to_string())
}

#[tauri::command]
pub fn get_system_info() -> SystemInfo {
    #[cfg(target_os = "windows")]
    {
        #[repr(C)]
        struct MemoryStatusEx {
            dw_length: u32,
            dw_memory_load: u32,
            ull_total_phys: u64,
            ull_avail_phys: u64,
            ull_total_page_file: u64,
            ull_avail_page_file: u64,
            ull_total_virtual: u64,
            ull_avail_virtual: u64,
            ull_avail_extended_virtual: u64,
        }

        #[link(name = "kernel32")]
        extern "system" {
            fn GlobalMemoryStatusEx(lp_buffer: *mut MemoryStatusEx) -> i32;
        }

        let mut status = MemoryStatusEx {
            dw_length: std::mem::size_of::<MemoryStatusEx>() as u32,
            dw_memory_load: 0,
            ull_total_phys: 0,
            ull_avail_phys: 0,
            ull_total_page_file: 0,
            ull_avail_page_file: 0,
            ull_total_virtual: 0,
            ull_avail_virtual: 0,
            ull_avail_extended_virtual: 0,
        };
        let ok = unsafe { GlobalMemoryStatusEx(&mut status) };
        if ok != 0 {
            let gb = (status.ull_total_phys as f64 / 1_073_741_824.0).round() as u64;
            return SystemInfo { ram_gb: gb };
        }
        SystemInfo { ram_gb: 0 }
    }

    #[cfg(not(target_os = "windows"))]
    {
        let mut ram_gb = 0;
        if let Ok(meminfo) = fs::read_to_string("/proc/meminfo") {
            for line in meminfo.lines() {
                if let Some(rest) = line.strip_prefix("MemTotal:") {
                    if let Some(kb_str) = rest.split_whitespace().next() {
                        if let Ok(kb) = kb_str.parse::<u64>() {
                            ram_gb = (kb as f64 / 1_048_576.0).round() as u64;
                        }
                    }
                    break;
                }
            }
        }
        SystemInfo { ram_gb }
    }
}

#[tauri::command]
pub async fn check_toolchains(app: AppHandle) -> Result<Vec<ToolchainInfo>, String> {
    let probes: [(&str, &[&str]); 12] = [
        ("python", &["--version"]),
        ("python3", &["--version"]),
        ("node", &["--version"]),
        ("rustc", &["--version"]),
        ("cargo", &["--version"]),
        ("gcc", &["--version"]),
        ("g++", &["--version"]),
        ("javac", &["-version"]),
        ("java", &["-version"]),
        ("dotnet", &["--version"]),
        ("go", &["version"]),
        ("git", &["--version"]),
    ];

    let mut results = Vec::with_capacity(probes.len());
    for (bin, args) in probes {
        let mut cmd = Command::new(bin);
        cmd.args(args);
        match run_streaming(&app, cmd, 5, false).await {
            Ok(res) if !res.timed_out && res.exit_code == Some(0) => {
                let first_line = res
                    .output
                    .lines()
                    .next()
                    .unwrap_or("available")
                    .trim()
                    .to_string();
                results.push(ToolchainInfo {
                    name: bin.to_string(),
                    available: true,
                    version: first_line,
                });
            }
            _ => results.push(ToolchainInfo {
                name: bin.to_string(),
                available: false,
                version: String::new(),
            }),
        }
    }

    Ok(results)
}

#[tauri::command]
pub async fn run_command(
    app: AppHandle,
    ws_state: State<'_, WorkspaceState>,
    command: String,
    timeout_secs: Option<u64>,
) -> Result<CommandResult, String> {
    let cmd_str = command.trim();
    if cmd_str.is_empty() {
        return Err("Command cannot be empty.".to_string());
    }

    let root = workspace_root(&app, &ws_state)?;
    let secs = timeout_secs.unwrap_or(DEFAULT_TIMEOUT_SECS);
    let _ = app.emit("cmd_output", format!("$ {cmd_str}"));

    let mut cmd = if cfg!(target_os = "windows") {
        let mut c = Command::new("cmd");
        c.arg("/C").arg(cmd_str);
        c
    } else {
        let mut c = Command::new("sh");
        c.arg("-c").arg(cmd_str);
        c
    };

    cmd.current_dir(&root);
    run_streaming(&app, cmd, secs, true).await
}

#[tauri::command]
pub async fn run_file(
    app: AppHandle,
    ws_state: State<'_, WorkspaceState>,
    path: String,
    content: Option<String>,
    timeout_secs: Option<u64>,
) -> Result<RunFileResult, String> {
    let root = workspace_root(&app, &ws_state)?;
    let file_path = resolve_safe_path(&root, &path)?;
    let secs = timeout_secs.unwrap_or(DEFAULT_TIMEOUT_SECS);

    if let Some(code) = content {
        if let Some(parent) = file_path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("Could not create parent directory: {e}"))?;
        }
        fs::write(&file_path, code).map_err(|e| format!("Could not write file: {e}"))?;
    }

    if !file_path.exists() {
        return Err(format!("File not found in workspace: {path}"));
    }

    let ext = file_path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    let file_dir = file_path.parent().unwrap_or(&root);
    let stem = file_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("program");

    let _ = app.emit("cmd_output", format!("$ run {path}"));

    match ext.as_str() {
        "py" => {
            let mut cmd = Command::new("python");
            cmd.arg(&file_path).current_dir(file_dir);
            let res = match run_streaming(&app, cmd, secs, true).await {
                Ok(r) => r,
                Err(_) => {
                    let mut fallback = Command::new("python3");
                    fallback.arg(&file_path).current_dir(file_dir);
                    run_streaming(&app, fallback, secs, true).await?
                }
            };
            Ok(RunFileResult {
                language: "python".to_string(),
                exit_code: res.exit_code,
                timed_out: res.timed_out,
                compile_output: String::new(),
                output: res.output,
            })
        }
        "js" | "mjs" | "cjs" => {
            let mut cmd = Command::new("node");
            cmd.arg(&file_path).current_dir(file_dir);
            let res = run_streaming(&app, cmd, secs, true).await?;
            Ok(RunFileResult {
                language: "javascript".to_string(),
                exit_code: res.exit_code,
                timed_out: res.timed_out,
                compile_output: String::new(),
                output: res.output,
            })
        }
        "go" => {
            let mut cmd = Command::new("go");
            cmd.arg("run").arg(&file_path).current_dir(file_dir);
            let res = run_streaming(&app, cmd, secs, true).await?;
            Ok(RunFileResult {
                language: "go".to_string(),
                exit_code: res.exit_code,
                timed_out: res.timed_out,
                compile_output: String::new(),
                output: res.output,
            })
        }
        "c" | "cpp" | "cc" | "cxx" => {
            let (lang, compiler) = if ext == "c" {
                ("c", "gcc")
            } else {
                ("cpp", "g++")
            };
            let exe_name = if cfg!(target_os = "windows") {
                format!("{stem}_out.exe")
            } else {
                format!("{stem}_out")
            };
            let exe_path = file_dir.join(exe_name);

            let mut compile = Command::new(compiler);
            compile
                .arg(&file_path)
                .arg("-o")
                .arg(&exe_path)
                .current_dir(file_dir);
            let cres = run_streaming(&app, compile, secs, true).await?;
            if cres.timed_out || cres.exit_code != Some(0) {
                return Ok(RunFileResult {
                    language: lang.to_string(),
                    exit_code: cres.exit_code,
                    timed_out: cres.timed_out,
                    compile_output: cres.output,
                    output: String::new(),
                });
            }

            let mut run = Command::new(&exe_path);
            run.current_dir(file_dir);
            let rres = run_streaming(&app, run, secs, true).await?;
            Ok(RunFileResult {
                language: lang.to_string(),
                exit_code: rres.exit_code,
                timed_out: rres.timed_out,
                compile_output: cres.output,
                output: rres.output,
            })
        }
        "rs" => {
            let has_cargo = file_dir.join("Cargo.toml").exists() || root.join("Cargo.toml").exists();
            if has_cargo {
                let cargo_dir = if file_dir.join("Cargo.toml").exists() {
                    file_dir
                } else {
                    root.as_path()
                };
                let mut cmd = Command::new("cargo");
                cmd.arg("run").arg("--quiet").current_dir(cargo_dir);
                let res = run_streaming(&app, cmd, secs, true).await?;
                return Ok(RunFileResult {
                    language: "rust".to_string(),
                    exit_code: res.exit_code,
                    timed_out: res.timed_out,
                    compile_output: String::new(),
                    output: res.output,
                });
            }

            let exe_name = if cfg!(target_os = "windows") {
                format!("{stem}_rs.exe")
            } else {
                format!("{stem}_rs")
            };
            let exe_path = file_dir.join(exe_name);

            let mut compile = Command::new("rustc");
            compile
                .arg(&file_path)
                .arg("-o")
                .arg(&exe_path)
                .current_dir(file_dir);
            let cres = run_streaming(&app, compile, secs, true).await?;
            if cres.timed_out || cres.exit_code != Some(0) {
                return Ok(RunFileResult {
                    language: "rust".to_string(),
                    exit_code: cres.exit_code,
                    timed_out: cres.timed_out,
                    compile_output: cres.output,
                    output: String::new(),
                });
            }

            let mut run = Command::new(&exe_path);
            run.current_dir(file_dir);
            let rres = run_streaming(&app, run, secs, true).await?;
            Ok(RunFileResult {
                language: "rust".to_string(),
                exit_code: rres.exit_code,
                timed_out: rres.timed_out,
                compile_output: cres.output,
                output: rres.output,
            })
        }
        "java" => {
            let mut compile = Command::new("javac");
            compile.arg(&file_path).current_dir(file_dir);
            let cres = run_streaming(&app, compile, secs, true).await?;
            if cres.timed_out || cres.exit_code != Some(0) {
                return Ok(RunFileResult {
                    language: "java".to_string(),
                    exit_code: cres.exit_code,
                    timed_out: cres.timed_out,
                    compile_output: cres.output,
                    output: String::new(),
                });
            }

            let mut run = Command::new("java");
            run.arg("-cp")
                .arg(file_dir)
                .arg(stem)
                .current_dir(file_dir);
            let rres = run_streaming(&app, run, secs, true).await?;
            Ok(RunFileResult {
                language: "java".to_string(),
                exit_code: rres.exit_code,
                timed_out: rres.timed_out,
                compile_output: cres.output,
                output: rres.output,
            })
        }
        "cs" => {
            let has_csproj = fs::read_dir(file_dir)
                .ok()
                .map(|entries| {
                    entries.filter_map(Result::ok).any(|e| {
                        e.path()
                            .extension()
                            .and_then(|s| s.to_str())
                            .map(|s| s.eq_ignore_ascii_case("csproj"))
                            .unwrap_or(false)
                    })
                })
                .unwrap_or(false);

            if !has_csproj {
                return Err(
                    "No .csproj found next to the .cs file. Create a project with `dotnet new console` via run_command first, then run_file."
                        .to_string(),
                );
            }

            let mut cmd = Command::new("dotnet");
            cmd.arg("run").current_dir(file_dir);
            let res = run_streaming(&app, cmd, secs, true).await?;
            Ok(RunFileResult {
                language: "csharp".to_string(),
                exit_code: res.exit_code,
                timed_out: res.timed_out,
                compile_output: String::new(),
                output: res.output,
            })
        }
        "ps1" => {
            let mut cmd = Command::new("powershell");
            cmd.args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
                .arg(&file_path)
                .current_dir(file_dir);
            let res = run_streaming(&app, cmd, secs, true).await?;
            Ok(RunFileResult {
                language: "powershell".to_string(),
                exit_code: res.exit_code,
                timed_out: res.timed_out,
                compile_output: String::new(),
                output: res.output,
            })
        }
        "sh" => {
            let mut cmd = Command::new("sh");
            cmd.arg(&file_path).current_dir(file_dir);
            let res = run_streaming(&app, cmd, secs, true).await?;
            Ok(RunFileResult {
                language: "shell".to_string(),
                exit_code: res.exit_code,
                timed_out: res.timed_out,
                compile_output: String::new(),
                output: res.output,
            })
        }
        _ => Err(format!("Unsupported file extension '.{ext}' for run_file.")),
    }
}

fn collect_files(root: &Path, dir: &Path, out: &mut Vec<String>) {
    if out.len() >= MAX_LIST_ENTRIES {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.filter_map(Result::ok) {
        if out.len() >= MAX_LIST_ENTRIES {
            break;
        }
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().to_string();
        if path.is_dir() {
            if SKIP_DIRS.contains(&name.as_str()) {
                continue;
            }
            collect_files(root, &path, out);
        } else if let Ok(rel) = path.strip_prefix(root) {
            out.push(rel.to_string_lossy().replace('\\', "/"));
        }
    }
}

#[tauri::command]
pub async fn fs_list(
    app: AppHandle,
    ws_state: State<'_, WorkspaceState>,
    subdir: Option<String>,
) -> Result<Vec<String>, String> {
    let root = workspace_root(&app, &ws_state)?;
    let start = match subdir {
        Some(ref s) if !s.trim().is_empty() => resolve_safe_path(&root, s)?,
        _ => root.clone(),
    };
    let mut files = Vec::new();
    collect_files(&root, &start, &mut files);
    files.sort();
    Ok(files)
}

#[tauri::command]
pub async fn fs_read(
    app: AppHandle,
    ws_state: State<'_, WorkspaceState>,
    path: String,
) -> Result<String, String> {
    let root = workspace_root(&app, &ws_state)?;
    let target = resolve_safe_path(&root, &path)?;
    let meta = fs::metadata(&target).map_err(|e| format!("File not found: {e}"))?;
    if meta.len() > MAX_READ_BYTES {
        return Err(format!(
            "File is too large to read directly ({} bytes, limit {} bytes).",
            meta.len(),
            MAX_READ_BYTES
        ));
    }
    fs::read_to_string(&target).map_err(|e| format!("Could not read file as UTF-8: {e}"))
}

#[tauri::command]
pub async fn fs_write(
    app: AppHandle,
    ws_state: State<'_, WorkspaceState>,
    path: String,
    content: String,
) -> Result<String, String> {
    let root = workspace_root(&app, &ws_state)?;
    let target = resolve_safe_path(&root, &path)?;
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Could not create parent directory: {e}"))?;
    }
    fs::write(&target, content).map_err(|e| format!("Could not write file: {e}"))?;
    Ok(format!("Saved {path}"))
}

#[tauri::command]
pub async fn fs_edit(
    app: AppHandle,
    ws_state: State<'_, WorkspaceState>,
    path: String,
    old_text: String,
    new_text: String,
) -> Result<String, String> {
    if old_text.is_empty() {
        return Err("old_text cannot be empty.".to_string());
    }
    let root = workspace_root(&app, &ws_state)?;
    let target = resolve_safe_path(&root, &path)?;
    let current =
        fs::read_to_string(&target).map_err(|e| format!("Could not read {path}: {e}"))?;

    let matches = current.matches(&old_text).count();
    if matches == 0 {
        return Err(format!("old_text was not found in {path}."));
    }
    if matches > 1 {
        return Err(format!(
            "old_text matched {matches} times in {path}; include more surrounding context so the edit is unique."
        ));
    }

    let updated = current.replacen(&old_text, &new_text, 1);
    fs::write(&target, updated).map_err(|e| format!("Could not write {path}: {e}"))?;
    Ok(format!("Edited {path}"))
}

#[tauri::command]
pub async fn fs_delete(
    app: AppHandle,
    ws_state: State<'_, WorkspaceState>,
    path: String,
) -> Result<String, String> {
    let root = workspace_root(&app, &ws_state)?;
    let target = resolve_safe_path(&root, &path)?;
    if !target.exists() {
        return Err(format!("Path does not exist: {path}"));
    }
    if target.is_dir() {
        fs::remove_dir_all(&target).map_err(|e| format!("Could not delete directory: {e}"))?;
    } else {
        fs::remove_file(&target).map_err(|e| format!("Could not delete file: {e}"))?;
    }
    Ok(format!("Deleted {path}"))
}

#[tauri::command]
pub async fn fs_search(
    app: AppHandle,
    ws_state: State<'_, WorkspaceState>,
    query: String,
    max_results: Option<usize>,
) -> Result<Vec<SearchHit>, String> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return Err("Search query cannot be empty.".to_string());
    }

    let root = workspace_root(&app, &ws_state)?;
    let limit = max_results.unwrap_or(50).clamp(1, 200);
    let mut files = Vec::new();
    collect_files(&root, &root, &mut files);

    let mut hits = Vec::new();
    for rel in files {
        if hits.len() >= limit {
            break;
        }
        let full = root.join(&rel);
        let Ok(meta) = fs::metadata(&full) else {
            continue;
        };
        if meta.len() > MAX_READ_BYTES {
            continue;
        }
        let Ok(text) = fs::read_to_string(&full) else {
            continue;
        };
        for (idx, line) in text.lines().enumerate() {
            if line.to_lowercase().contains(&q) {
                let clipped: String = line.trim().chars().take(180).collect();
                hits.push(SearchHit {
                    path: rel.clone(),
                    line: idx + 1,
                    text: clipped,
                });
                if hits.len() >= limit {
                    break;
                }
            }
        }
    }

    Ok(hits)
}

fn decode_base64(input: &str) -> Result<Vec<u8>, String> {
    let stripped = match input.find(";base64,") {
        Some(idx) => &input[idx + 8..],
        None => input,
    };

    fn val(b: u8) -> Option<u8> {
        match b {
            b'A'..=b'Z' => Some(b - b'A'),
            b'a'..=b'z' => Some(b - b'a' + 26),
            b'0'..=b'9' => Some(b - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }

    let mut out = Vec::with_capacity(stripped.len() * 3 / 4);
    let mut buf: u32 = 0;
    let mut bits: u32 = 0;
    for &b in stripped.as_bytes() {
        if b.is_ascii_whitespace() || b == b'=' {
            continue;
        }
        let v = val(b).ok_or_else(|| format!("Invalid base64 character: {}", b as char))?;
        buf = (buf << 6) | (v as u32);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((buf >> bits) & 0xff) as u8);
        }
    }
    Ok(out)
}

#[tauri::command]
pub async fn fs_write_binary(
    app: AppHandle,
    ws_state: State<'_, WorkspaceState>,
    path: String,
    base64_data: String,
) -> Result<String, String> {
    let bytes = decode_base64(&base64_data)?;
    if bytes.is_empty() {
        return Err("Decoded binary data is empty.".to_string());
    }
    let root = workspace_root(&app, &ws_state)?;
    let target = resolve_safe_path(&root, &path)?;
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Could not create parent directory: {e}"))?;
    }
    fs::write(&target, &bytes).map_err(|e| format!("Could not write binary file: {e}"))?;
    Ok(format!("Saved {path} ({} bytes)", bytes.len()))
}

#[tauri::command]
pub async fn generate_image(
    app: AppHandle,
    ws_state: State<'_, WorkspaceState>,
    api_url: String,
    prompt: String,
    path: String,
    width: Option<u32>,
    height: Option<u32>,
    negative_prompt: Option<String>,
) -> Result<String, String> {
    let base = api_url.trim().trim_end_matches('/');
    if base.is_empty() {
        return Ok(
            "Local Image API URL is not configured in Settings. Use generate_svg or generate_pixel_art instead (or ask the user to set an Automatic1111/Forge URL like http://127.0.0.1:7860 in Settings)."
                .to_string(),
        );
    }
    if !base.starts_with("http://") && !base.starts_with("https://") {
        return Err("Image API URL must start with http:// or https://".to_string());
    }
    let endpoint = format!("{base}/sdapi/v1/txt2img");
    let w = width.unwrap_or(512).clamp(64, 2048);
    let h = height.unwrap_or(512).clamp(64, 2048);
    let payload = serde_json::json!({
        "prompt": prompt,
        "negative_prompt": negative_prompt.unwrap_or_default(),
        "width": w,
        "height": h,
        "steps": 20,
    });

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(120))
        .build()
        .map_err(|e| format!("Could not create HTTP client: {e}"))?;

    let resp = client
        .post(&endpoint)
        .json(&payload)
        .send()
        .await
        .map_err(|e| {
            format!(
                "Could not reach Image API at {endpoint}: {e}. Try generate_svg or generate_pixel_art instead."
            )
        })?;

    if !resp.status().is_success() {
        let code = resp.status();
        let body = resp.text().await.unwrap_or_default();
        return Err(format!("Image API returned HTTP {code}: {body}"));
    }

    let json: serde_json::Value = resp
        .json()
        .await
        .map_err(|e| format!("Invalid JSON from Image API: {e}"))?;

    let b64 = json
        .get("images")
        .and_then(|v| v.as_array())
        .and_then(|arr| arr.first())
        .and_then(|v| v.as_str())
        .ok_or_else(|| "Image API response did not include images[0].".to_string())?;

    let bytes = decode_base64(b64)?;
    if bytes.is_empty() {
        return Err("Image API returned empty image bytes.".to_string());
    }

    let root = workspace_root(&app, &ws_state)?;
    let target = resolve_safe_path(&root, &path)?;
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Could not create parent directory: {e}"))?;
    }
    fs::write(&target, &bytes).map_err(|e| format!("Could not save generated image: {e}"))?;
    Ok(format!("Saved generated image to {path} ({} bytes)", bytes.len()))
}
