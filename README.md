# Code Agent (Tauri v2)

Local AI coding agent desktop app powered by Tauri v2 and Ollama (`qwen3.5:9b` by default).

## Project layout

- `src/index.html` — Dark-themed coding agent UI, live preview, editor, mini terminal, and 6 browser-sandbox tools.
- `src/shim.js` — Tauri v2 IPC bridge (`window.__TAURI__.core.invoke` / `window.__TAURI__.event.listen`), retryable setup banner, auto-thinking toggle (`shouldThink`), rolling file tree + conversation summary memory, and 15-step tool loop.
- `src-tauri/` — Rust backend (`engine.rs`, `lib.rs`, `main.rs`, `Cargo.toml`, `build.rs`, `tauri.conf.json`, `capabilities/default.json`).
- `.github/workflows/release.yml` — Windows NSIS release workflow that creates and pushes `v1.1.<run_number>` before publishing with `tauri-apps/tauri-action@v0`.

## Pushing and triggering the first release

1. Extract this archive into the root of `BundleCrumbler/code-agent` (replacing the old Electron files).
2. In GitHub: **Settings → Actions → General → Workflow permissions**, enable **Read and write permissions**.
3. Commit and push to `main` (or trigger **Actions → Release → Run workflow**).
4. Download `Code Agent_1.1.0_x64-setup.exe` from the **Releases** tab.

## Local development

```bash
npm install
npm run tauri dev
```
