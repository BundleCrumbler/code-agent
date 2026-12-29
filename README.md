# Code Helper (Native Rust)

Pure native Rust local AI coding agent built with **`eframe` / `egui`** and **Ollama** — zero HTML, CSS, JavaScript, Node.js, or WebView2.

## Highlights
- **Dark charcoal & terracotta UI**: `#262624` background, `#1e1e1c` surfaces, `#c08a70` accent, `#e8e6df` ivory text.
- **Default model**: `mimo-v2.6:9b` (12–16 GB RAM tier), with presets for `qwen3:4b`, `qwen2.5-coder:7b`, `qwen3.5:9b`, `qwen2.5-coder:14b`, `qwen3:14b`, `qwen3.8:27b`, and `qwen3.6:35b-coding`, plus live `/api/tags` refresh.
- **Action-first tool loop**: top-level `think`, lean conditional tool loading (asset tools included only when asked), `<tool_call>` / fenced / bare JSON fallback parser, 1-time skipped-tool retry nudge, and `MAX_TOOL_STEPS = 20`.
- **Safe workspace tools**: `workspace_list`, `workspace_read`, `workspace_write`, `workspace_edit`, `workspace_delete`, `fs_write_binary`, and live-streaming `run_command`.
- **Binary-safe Undo disk edits**: per-turn snapshots restore or remove both text and binary (`.png`) files cleanly.
- **Built-in asset tools**: `generate_svg`, `generate_pixel_art` (pure-Rust PNG encoder), `generate_3d_obj` (Wavefront `.obj`), and optional `generate_image` (local Stable Diffusion WebUI API URL).
- **Safety prompts**: inline **Allow once / Trust AI (skip prompts) / Deny** card whenever Trust AI is off.

## Build & Run
```bash
cargo test
cargo run --release
```

Requires [Ollama](https://ollama.com) running locally (default `http://127.0.0.1:11434`).
