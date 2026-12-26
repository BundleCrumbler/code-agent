use serde::Serialize;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tauri::{AppHandle, Manager};
use tokio::process::Command;

#[cfg(target_os = "windows")]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

const DEFAULT_TIMEOUT_SECS: u64 = 30;
const MAX_OUTPUT_CHARS: usize = 16_000;
const MAX_READ_BYTES: u64 = 102_400;
const MAX_LIST_ENTRIES: usize = 200;

const SKIP_DIRS: [&str; 5] = ["target", "node_modules", ".git", "bin", "obj"];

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

fn workspace_root(app: &AppHandle) -> Result<PathBuf, String> {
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
                return Err("Absolute paths are not allowed; use a path relative to the workspace.".to_string());
            }
        }
    }

    if clean.as_os_str().is_empty() {
        return Err("Invalid workspace path.".to_string());
    }

    let joined = root.join(&clean);

    // Extra symlink/canonical check when the path already exists on disk
    if joined.exists() {
        let canon_root = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
        let canon_target = fs::canonicalize(&joined)
            .map_err(|e| format!("Could not resolve path: {e}"))?;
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

fn combine_streams(stdout: &[u8], stderr: &[u8]) -> String {
    let out = String::from_utf8_lossy(stdout);
    let err = String::from_utf8_lossy(stderr);
    let mut combined = String::new();
    if !out.trim().is_empty() {
        combined.push_str(&out);
    }
    if !err.trim().is_empty() {
        if !combined.is_empty() && !combined.ends_with('\n') {
            combined.push('\n');
        }
        combined.push_str(&err);
    }
    cap_output(combined.trim_end())
}

fn configure_hidden(cmd: &mut Command) {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    #[cfg(target_os = "windows")]
    {
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
}

async fn run_with_timeout(cmd: &mut Command, timeout_secs: u64) -> Result<CommandResult, String> {
    configure_hidden(cmd);
    let secs = timeout_secs.clamp(1, 120);

    match tokio::time::timeout(Duration::from_secs(secs), cmd.output()).await {
        Ok(Ok(out)) => Ok(CommandResult {
            exit_code: out.status.code(),
            timed_out: false,
            output: combine_streams(&out.stdout, &out.stderr),
        }),
        Ok(Err(e)) => Err(format!("Failed to run process: {e}")),
        Err(_) => Ok(CommandResult {
            exit_code: None,
            timed_out: true,
            output: format!("Command timed out after {secs}s."),
        }),
    }
}

#[tauri::command]
pub async fn check_toolchains() -> Result<Vec<ToolchainInfo>, String> {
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
        match run_with_timeout(&mut cmd, 5).await {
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
    command: String,
    timeout_secs: Option<u64>,
) -> Result<CommandResult, String> {
    let cmd_str = command.trim();
    if cmd_str.is_empty() {
        return Err("Command cannot be empty.".to_string());
    }

    let root = workspace_root(&app)?;
    let secs = timeout_secs.unwrap_or(DEFAULT_TIMEOUT_SECS);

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
    run_with_timeout(&mut cmd, secs).await
}

#[tauri::command]
pub async fn run_file(
    app: AppHandle,
    path: String,
    content: Option<String>,
    timeout_secs: Option<u64>,
) -> Result<RunFileResult, String> {
    let root = workspace_root(&app)?;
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

    match ext.as_str() {
        "py" => {
            let mut cmd = Command::new("python");
            cmd.arg(&file_path).current_dir(file_dir);
            let res = match run_with_timeout(&mut cmd, secs).await {
                Ok(r) => r,
                Err(_) => {
                    let mut fallback = Command::new("python3");
                    fallback.arg(&file_path).current_dir(file_dir);
                    run_with_timeout(&mut fallback, secs).await?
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
            let res = run_with_timeout(&mut cmd, secs).await?;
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
            let res = run_with_timeout(&mut cmd, secs).await?;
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
            let cres = run_with_timeout(&mut compile, secs).await?;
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
            let rres = run_with_timeout(&mut run, secs).await?;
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
                let res = run_with_timeout(&mut cmd, secs).await?;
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
            let cres = run_with_timeout(&mut compile, secs).await?;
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
            let rres = run_with_timeout(&mut run, secs).await?;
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
            let cres = run_with_timeout(&mut compile, secs).await?;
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
            let rres = run_with_timeout(&mut run, secs).await?;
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
            let res = run_with_timeout(&mut cmd, secs).await?;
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
            let res = run_with_timeout(&mut cmd, secs).await?;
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
            let res = run_with_timeout(&mut cmd, secs).await?;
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
pub async fn fs_list(app: AppHandle, subdir: Option<String>) -> Result<Vec<String>, String> {
    let root = workspace_root(&app)?;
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
pub async fn fs_read(app: AppHandle, path: String) -> Result<String, String> {
    let root = workspace_root(&app)?;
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
pub async fn fs_write(app: AppHandle, path: String, content: String) -> Result<String, String> {
    let root = workspace_root(&app)?;
    let target = resolve_safe_path(&root, &path)?;
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Could not create parent directory: {e}"))?;
    }
    fs::write(&target, content).map_err(|e| format!("Could not write file: {e}"))?;
    Ok(format!("Saved {path}"))
}

#[tauri::command]
pub async fn fs_delete(app: AppHandle, path: String) -> Result<String, String> {
    let root = workspace_root(&app)?;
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
    query: String,
    max_results: Option<usize>,
) -> Result<Vec<SearchHit>, String> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return Err("Search query cannot be empty.".to_string());
    }

    let root = workspace_root(&app)?;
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
