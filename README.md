# Code Agent (Tauri v2 · Multi-Language)

Local AI coding agent desktop app powered by Tauri v2 and Ollama (`mimo-v2.6:9b` by default). Supports both in-browser HTML/CSS/JS live preview and native on-disk compiling/running for **Python, Java, Rust, C, C++, C#, Go, Node.js, PowerShell, and Shell**.

## Built-in AI tools

- **Browser sandbox (web apps)**: `list_files`, `read_file`, `write_file`, `edit_file`, `run_js`, `check_preview`
- **Native workspace (multi-language)**: `check_toolchains`, `run_file`, `run_command`, `workspace_list`, `workspace_read`, `workspace_write`, `workspace_delete`, `workspace_search`

## Optional local compilers/runtimes

Install any toolchains you want the agent to compile and run (it calls `check_toolchains` to see what is on `PATH`):

- Python (`python` / `python3`)
- Node.js (`node`)
- Rust (`rustc`, `cargo`)
- C / C++ (`gcc`, `g++` via MSYS2/MinGW or LLVM)
- Java (`javac`, `java` via Eclipse Temurin / OpenJDK)
- C# (`dotnet` .NET SDK)
- Go (`go`)

## Pushing and releasing

1. Extract this zip into the root of `BundleCrumbler/code-agent` (replacing old files).
2. Confirm **Settings → Actions → General → Workflow permissions** is set to **Read and write permissions**.
3. Push to `main` (or run **Actions → Release → Run workflow**).
4. Download `Code Agent_1.1.0_x64-setup.exe` from **Releases**.
