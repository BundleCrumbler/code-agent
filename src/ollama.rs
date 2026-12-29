use crate::tools::{
    asset_tool_schemas, build_disk_tree_summary, core_tool_schemas, execute_tool, is_risky_tool,
    UndoSnapshot,
};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::time::Duration;

pub const MAX_TOOL_STEPS: usize = 20;

pub const CODE_HELPER_IDENTITY: &str =
    "You are Code Helper, a local AI coding agent running on the user's computer via Ollama. \
Always identify as Code Helper (never Claude, Anthropic, or OpenAI). \
ACT FIRST, DO NOT EXPLAIN: whenever the user asks you to build, make, create, fix, edit, write, add, or run something, \
DO NOT give tutorials, 'here's what you can do', or summaries of steps. Immediately call your tools to create/edit the files, \
run commands to verify them, and fix errors yourself. Only summarize briefly AFTER your tools have actually completed the work.";

#[derive(Debug, Clone)]
pub enum ApprovalDecision {
    AllowOnce,
    TrustAi,
    Deny,
}

#[derive(Debug, Clone)]
pub struct ApprovalRequest {
    pub tool_name: String,
    pub detail: String,
    pub reply_tx: Sender<ApprovalDecision>,
}

#[derive(Debug, Clone)]
pub enum AgentEvent {
    ThinkingChunk(String),
    TextChunk(String),
    ResetDraft,
    ToolStart { name: String, summary: String },
    ToolDone { name: String, ok: bool, summary: String },
    TerminalLine(String),
    ApprovalNeeded(ApprovalRequest),
    UndoReady(UndoSnapshot),
    Finished { error: Option<String>, cancelled: bool },
}

#[derive(Debug, Clone)]
pub struct ParsedToolCall {
    pub name: String,
    pub arguments: Value,
}

const ACTION_WORDS: &[&str] = &[
    "code", "file", "files", "app", "game", "page", "site", "website", "button", "ui", "form",
    "build", "fix", "make", "create", "write", "add", "edit", "run", "update", "change", "remove",
    "delete", "refactor", "debug", "patch", "implement", "compile", "test", "script", "function",
    "class", "component", "module", "html", "css", "js", "javascript", "typescript", "python",
    "rust", "java", "c++", "cpp", "c#", "go", "golang", "shell", "bash", "ps1", "workspace",
    "snake", "todo", "calculator", "timer", "canvas", "error", "bug", "crash", "sprite", "icon",
    "logo", "3d", "model", "mesh", "texture", "svg", "pixel", "image", "obj", "asset",
];

const ASSET_WORDS: &[&str] = &[
    "asset", "assets", "image", "images", "img", "svg", "svgs", "sprite", "sprites", "pixel",
    "pixels", "pixel-art", "3d", "obj", "objs", "mesh", "meshes", "texture", "textures", "icon",
    "icons", "logo", "logos", "art", "tileset", "tilesets", "model", "models", "illustration",
    "illustrations",
];

fn contains_word(text_lower: &str, words: &[&str]) -> bool {
    text_lower
        .split(|c: char| !c.is_alphanumeric() && c != '+' && c != '#' && c != '-')
        .any(|tok| !tok.is_empty() && words.contains(&tok))
}

pub fn is_casual_or_simple_question(user_text: &str) -> bool {
    let trimmed = user_text.trim();
    if trimmed.is_empty() {
        return true;
    }
    let lower = trimmed
        .to_lowercase()
        .trim_end_matches(['!', '.', '?', ' '])
        .to_string();
    let greetings = [
        "hi", "hey", "hello", "yo", "sup", "thanks", "thank you", "ok", "okay", "cool", "nice",
        "who are you", "what is your name", "help",
    ];
    if greetings.contains(&lower.as_str()) {
        return true;
    }
    let is_simple_fact = lower.starts_with("what is ")
        || lower.starts_with("who is ")
        || lower.starts_with("what's ")
        || lower.starts_with("who's ");
    if is_simple_fact && !contains_word(&lower, ACTION_WORDS) && trimmed.len() < 100 {
        return true;
    }
    false
}

pub fn looks_like_action_request(user_text: &str) -> bool {
    if is_casual_or_simple_question(user_text) {
        return false;
    }
    let lower = user_text.to_lowercase();
    contains_word(&lower, ACTION_WORDS)
        || user_text.contains("```")
        || user_text.contains('`')
        || user_text.contains(".py")
        || user_text.contains(".rs")
        || user_text.contains(".js")
        || user_text.contains(".ts")
        || user_text.contains(".html")
}

pub fn should_think(user_text: &str, has_tools: bool, is_follow_up: bool) -> bool {
    let trimmed = user_text.trim();
    if trimmed.is_empty() {
        return false;
    }
    if is_follow_up {
        if has_tools {
            return true;
        }
        let lower = trimmed.to_lowercase();
        return contains_word(&lower, &["error", "exception", "failed", "fix", "syntax", "bug"]);
    }
    if is_casual_or_simple_question(trimmed) {
        return false;
    }
    has_tools || contains_word(&trimmed.to_lowercase(), ACTION_WORDS) || trimmed.len() >= 120
}

pub fn needs_asset_tools(user_text: &str) -> bool {
    contains_word(&user_text.to_lowercase(), ASSET_WORDS)
}

fn normalize_call_value(v: &Value, valid: &HashSet<String>) -> Option<ParsedToolCall> {
    let obj = v.as_object()?;
    let fn_obj = obj.get("function").and_then(|f| f.as_object()).unwrap_or(obj);
    let name = fn_obj.get("name")?.as_str()?.trim().to_string();
    if name.is_empty() || !valid.contains(&name) {
        return None;
    }
    let mut args = fn_obj
        .get("arguments")
        .or_else(|| fn_obj.get("parameters"))
        .or_else(|| fn_obj.get("args"))
        .cloned()
        .unwrap_or_else(|| json!({}));
    if let Some(s) = args.as_str() {
        args = serde_json::from_str::<Value>(s).unwrap_or_else(|_| json!({}));
    }
    if !args.is_object() {
        args = json!({});
    }
    Some(ParsedToolCall {
        name,
        arguments: args,
    })
}

fn push_parsed_json(raw: &str, valid: &HashSet<String>, out: &mut Vec<ParsedToolCall>) {
    let Ok(val) = serde_json::from_str::<Value>(raw.trim()) else {
        return;
    };
    if let Some(arr) = val.as_array() {
        for item in arr {
            if let Some(c) = normalize_call_value(item, valid) {
                out.push(c);
            }
        }
    } else if let Some(c) = normalize_call_value(&val, valid) {
        out.push(c);
    }
}

pub fn parse_text_tool_calls(content: &str, valid: &HashSet<String>) -> Vec<ParsedToolCall> {
    let mut out = Vec::new();

    // 1. <tool_call>{...}</tool_call> tags
    let mut rest = content;
    while let Some(start) = rest.find("<tool_call>") {
        let after = &rest[start + "<tool_call>".len()..];
        let Some(end) = after.find("</tool_call>") else {
            break;
        };
        push_parsed_json(&after[..end], valid, &mut out);
        rest = &after[end + "</tool_call>".len()..];
    }
    if !out.is_empty() {
        return out;
    }

    // 2. Fenced ```json / ```tool_call blocks
    let mut scan = content;
    while let Some(start) = scan.find("```") {
        let after = &scan[start + 3..];
        let Some(end) = after.find("```") else {
            break;
        };
        let block = &after[..end];
        let body = if let Some(nl) = block.find('\n') {
            block[nl + 1..].trim()
        } else {
            block.trim()
        };
        if body.starts_with('{') || body.starts_with('[') {
            push_parsed_json(body, valid, &mut out);
        }
        scan = &after[end + 3..];
    }
    if !out.is_empty() {
        return out;
    }

    // 3. Bare JSON object or array
    let trimmed = content.trim();
    if (trimmed.starts_with('{') && trimmed.ends_with('}'))
        || (trimmed.starts_with('[') && trimmed.ends_with(']'))
    {
        push_parsed_json(trimmed, valid, &mut out);
    }
    out
}

pub fn strip_tool_call_markup(content: &str) -> String {
    let mut result = String::new();
    let mut rest = content;
    while let Some(start) = rest.find("<tool_call>") {
        result.push_str(&rest[..start]);
        let after = &rest[start + "<tool_call>".len()..];
        if let Some(end) = after.find("</tool_call>") {
            rest = &after[end + "</tool_call>".len()..];
        } else {
            rest = "";
            break;
        }
    }
    result.push_str(rest);
    result.trim().to_string()
}

pub fn fetch_installed_models(ollama_url: &str) -> Result<Vec<String>, String> {
    let base = ollama_url.trim().trim_end_matches('/');
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()
        .map_err(|e| e.to_string())?;
    let resp = client
        .get(format!("{base}/api/tags"))
        .send()
        .map_err(|e| format!("Ollama unreachable: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("HTTP {}", resp.status()));
    }
    let body: Value = resp.json().map_err(|e| e.to_string())?;
    let mut models: Vec<String> = body
        .get("models")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|m| m.get("name").and_then(|n| n.as_str()).map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default();
    models.sort();
    Ok(models)
}

pub fn check_latest_release(current_version: &str) -> Option<String> {
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(6))
        .build()
        .ok()?;
    let resp = client
        .get("https://api.github.com/repos/BundleCrumbler/code-agent/releases/latest")
        .header("User-Agent", "CodeHelper-Native")
        .send()
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let json: Value = resp.json().ok()?;
    let tag = json.get("tag_name").and_then(|v| v.as_str())?.trim();
    let norm_tag = tag.trim_start_matches('v');
    let norm_cur = current_version.trim_start_matches('v');
    if !norm_tag.is_empty() && norm_tag != norm_cur {
        Some(tag.to_string())
    } else {
        None
    }
}

pub struct AgentRequest {
    pub ollama_url: String,
    pub model: String,
    pub num_ctx: u32,
    pub trust_ai: bool,
    pub image_api_url: String,
    pub workspace_root: PathBuf,
    pub history: Vec<Value>,
    pub user_prompt: String,
    pub cancel: Arc<AtomicBool>,
}

fn summarize_tool_args(name: &str, args: &Value) -> String {
    if let Some(p) = args.get("path").and_then(|v| v.as_str()) {
        return format!("{name}({p})");
    }
    if let Some(c) = args.get("command").and_then(|v| v.as_str()) {
        let short: String = c.chars().take(60).collect();
        return format!("{name}: {short}");
    }
    name.to_string()
}

pub fn run_agent_turn(req: AgentRequest, tx: Sender<AgentEvent>) {
    let base = req.ollama_url.trim().trim_end_matches('/').to_string();
    let include_assets = needs_asset_tools(&req.user_prompt);
    let mut tools = core_tool_schemas();
    if include_assets {
        tools.extend(asset_tool_schemas());
    }

    let valid_names: HashSet<String> = tools
        .iter()
        .filter_map(|t| {
            t.get("function")
                .and_then(|f| f.get("name"))
                .and_then(|n| n.as_str())
                .map(|s| s.to_string())
        })
        .collect();

    let disk_tree = build_disk_tree_summary(&req.workspace_root);
    let tool_note = if include_assets {
        "Tools: workspace_list, workspace_read, workspace_write, workspace_edit, workspace_delete, fs_write_binary, run_command, generate_svg, generate_pixel_art, generate_3d_obj, generate_image."
    } else {
        "Tools: workspace_list, workspace_read, workspace_write, workspace_edit, workspace_delete, fs_write_binary, run_command."
    };

    let system_prompt = if disk_tree.is_empty() {
        format!("{CODE_HELPER_IDENTITY}\n\n{tool_note}")
    } else {
        format!("{CODE_HELPER_IDENTITY}\n\n{tool_note}\n\n{disk_tree}")
    };

    let mut messages = vec![json!({ "role": "system", "content": system_prompt })];
    let keep_from = req.history.len().saturating_sub(12);
    messages.extend(req.history[keep_from..].iter().cloned());

    let client = match reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(300))
        .build()
    {
        Ok(c) => c,
        Err(e) => {
            let _ = tx.send(AgentEvent::Finished {
                error: Some(format!("HTTP client error: {e}")),
                cancelled: false,
            });
            return;
        }
    };

    let (term_tx, term_rx) = std::sync::mpsc::channel::<String>();
    let term_forward = tx.clone();
    std::thread::spawn(move || {
        while let Ok(line) = term_rx.recv() {
            if term_forward.send(AgentEvent::TerminalLine(line)).is_err() {
                break;
            }
        }
    });

    let mut trust_ai = req.trust_ai;
    let mut snapshot = UndoSnapshot::default();
    let mut nudged = false;

    for step in 0..MAX_TOOL_STEPS {
        if req.cancel.load(Ordering::Relaxed) {
            if !snapshot.is_empty() {
                let _ = tx.send(AgentEvent::UndoReady(snapshot));
            }
            let _ = tx.send(AgentEvent::Finished {
                error: None,
                cancelled: true,
            });
            return;
        }

        let think = should_think(&req.user_prompt, true, step > 0);
        // `think` is strictly top-level in Ollama's /api/chat payload (never inside `options`).
        let payload = json!({
            "model": req.model,
            "messages": messages,
            "stream": true,
            "think": think,
            "tools": tools,
            "options": {
                "num_ctx": req.num_ctx
            }
        });

        let resp = match client
            .post(format!("{base}/api/chat"))
            .json(&payload)
            .send()
        {
            Ok(r) => r,
            Err(e) => {
                if !snapshot.is_empty() {
                    let _ = tx.send(AgentEvent::UndoReady(snapshot));
                }
                let _ = tx.send(AgentEvent::Finished {
                    error: Some(format!("Could not reach Ollama at {base}: {e}")),
                    cancelled: false,
                });
                return;
            }
        };

        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().unwrap_or_default();
            if !snapshot.is_empty() {
                let _ = tx.send(AgentEvent::UndoReady(snapshot));
            }
            let _ = tx.send(AgentEvent::Finished {
                error: Some(format!("Ollama returned HTTP {status}: {body}")),
                cancelled: false,
            });
            return;
        }

        let mut content = String::new();
        let mut raw_tool_calls: Vec<Value> = Vec::new();
        let mut reader = BufReader::new(resp);
        let mut line = String::new();

        loop {
            if req.cancel.load(Ordering::Relaxed) {
                if !snapshot.is_empty() {
                    let _ = tx.send(AgentEvent::UndoReady(snapshot));
                }
                let _ = tx.send(AgentEvent::Finished {
                    error: None,
                    cancelled: true,
                });
                return;
            }
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) => break,
                Ok(_) => {
                    let trimmed = line.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    let Ok(parsed) = serde_json::from_str::<Value>(trimmed) else {
                        continue;
                    };
                    if let Some(err) = parsed.get("error").and_then(|v| v.as_str()) {
                        if !snapshot.is_empty() {
                            let _ = tx.send(AgentEvent::UndoReady(snapshot));
                        }
                        let _ = tx.send(AgentEvent::Finished {
                            error: Some(format!("Ollama error: {err}")),
                            cancelled: false,
                        });
                        return;
                    }
                    if let Some(msg) = parsed.get("message") {
                        if let Some(t) = msg.get("thinking").and_then(|v| v.as_str()) {
                            if !t.is_empty() {
                                let _ = tx.send(AgentEvent::ThinkingChunk(t.to_string()));
                            }
                        }
                        if let Some(c) = msg.get("content").and_then(|v| v.as_str()) {
                            if !c.is_empty() {
                                content.push_str(c);
                                let _ = tx.send(AgentEvent::TextChunk(c.to_string()));
                            }
                        }
                        if let Some(calls) = msg.get("tool_calls").and_then(|v| v.as_array()) {
                            for call in calls {
                                raw_tool_calls.push(call.clone());
                            }
                        }
                    }
                }
                Err(e) => {
                    if !snapshot.is_empty() {
                        let _ = tx.send(AgentEvent::UndoReady(snapshot));
                    }
                    let _ = tx.send(AgentEvent::Finished {
                        error: Some(format!("Stream error: {e}")),
                        cancelled: false,
                    });
                    return;
                }
            }
        }

        let mut parsed_calls: Vec<ParsedToolCall> = raw_tool_calls
            .iter()
            .filter_map(|v| normalize_call_value(v, &valid_names))
            .collect();

        // Fallback parser for local models that emit <tool_call> or JSON inside content.
        if parsed_calls.is_empty() && !content.is_empty() {
            let fallback = parse_text_tool_calls(&content, &valid_names);
            if !fallback.is_empty() {
                parsed_calls = fallback;
                if strip_tool_call_markup(&content).is_empty() {
                    let _ = tx.send(AgentEvent::ResetDraft);
                }
            }
        }

        let mut assistant_msg = json!({
            "role": "assistant",
            "content": content,
        });
        if !parsed_calls.is_empty() {
            let tc_json: Vec<Value> = parsed_calls
                .iter()
                .map(|c| {
                    json!({
                        "function": {
                            "name": c.name,
                            "arguments": c.arguments
                        }
                    })
                })
                .collect();
            assistant_msg["tool_calls"] = Value::Array(tc_json);
        }
        messages.push(assistant_msg);

        if parsed_calls.is_empty() {
            // One-time sharper retry nudge when step 0 skips tools on an action prompt.
            if !nudged && step == 0 && looks_like_action_request(&req.user_prompt) {
                nudged = true;
                let _ = tx.send(AgentEvent::ResetDraft);
                messages.push(json!({
                    "role": "user",
                    "content": "You did not call any tool. Call workspace_write or workspace_edit right now to create or update the actual files. Do not explain first."
                }));
                continue;
            }
            break;
        }

        for call in parsed_calls {
            if req.cancel.load(Ordering::Relaxed) {
                if !snapshot.is_empty() {
                    let _ = tx.send(AgentEvent::UndoReady(snapshot));
                }
                let _ = tx.send(AgentEvent::Finished {
                    error: None,
                    cancelled: true,
                });
                return;
            }

            let summary = summarize_tool_args(&call.name, &call.arguments);

            if is_risky_tool(&call.name) && !trust_ai {
                let (reply_tx, reply_rx) = std::sync::mpsc::channel();
                let detail = serde_json::to_string_pretty(&call.arguments)
                    .unwrap_or_else(|_| summary.clone());
                let _ = tx.send(AgentEvent::ApprovalNeeded(ApprovalRequest {
                    tool_name: call.name.clone(),
                    detail,
                    reply_tx,
                }));
                match reply_rx.recv() {
                    Ok(ApprovalDecision::AllowOnce) => {}
                    Ok(ApprovalDecision::TrustAi) => {
                        trust_ai = true;
                    }
                    Ok(ApprovalDecision::Deny) | Err(_) => {
                        let denied = "Denied by user.".to_string();
                        let _ = tx.send(AgentEvent::ToolDone {
                            name: call.name.clone(),
                            ok: false,
                            summary: format!("{summary} — denied"),
                        });
                        messages.push(json!({
                            "role": "tool",
                            "name": call.name,
                            "content": denied
                        }));
                        continue;
                    }
                }
            }

            let _ = tx.send(AgentEvent::ToolStart {
                name: call.name.clone(),
                summary: summary.clone(),
            });

            let result = execute_tool(
                &req.workspace_root,
                &call.name,
                &call.arguments,
                &req.image_api_url,
                &mut snapshot,
                Some(&term_tx),
            );

            match result {
                Ok(out) => {
                    let _ = tx.send(AgentEvent::ToolDone {
                        name: call.name.clone(),
                        ok: true,
                        summary: format!("{summary} — done"),
                    });
                    messages.push(json!({
                        "role": "tool",
                        "name": call.name,
                        "content": out
                    }));
                }
                Err(err) => {
                    let _ = tx.send(AgentEvent::ToolDone {
                        name: call.name.clone(),
                        ok: false,
                        summary: format!("{summary} — error"),
                    });
                    messages.push(json!({
                        "role": "tool",
                        "name": call.name,
                        "content": format!("Error: {err}")
                    }));
                }
            }
        }
    }

    if !snapshot.is_empty() {
        let _ = tx.send(AgentEvent::UndoReady(snapshot));
    }
    let _ = tx.send(AgentEvent::Finished {
        error: None,
        cancelled: false,
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn should_think_handles_greetings_and_coding() {
        assert!(!should_think("hi", true, false));
        assert!(!should_think("who are you?", true, false));
        assert!(!should_think("what is recursion?", true, false));
        assert!(should_think("make snake", true, false));
        assert!(should_think("build a todo app", true, false));
        assert!(should_think("generate a pixel art sprite", true, false));
    }

    #[test]
    fn lean_vs_asset_tool_selection() {
        assert!(!needs_asset_tools("fix the bug in main.rs"));
        assert!(needs_asset_tools("create a pixel art sprite"));
        assert!(needs_asset_tools("make a 3d tree obj model"));
        assert!(needs_asset_tools("generate an svg logo"));
    }

    #[test]
    fn fallback_tool_call_parser_variants() {
        let valid: HashSet<String> = ["workspace_write", "workspace_edit"]
            .into_iter()
            .map(String::from)
            .collect();

        let tag = r#"<tool_call>{"name":"workspace_write","arguments":{"path":"a.py","content":"print(1)"}}</tool_call>"#;
        let c1 = parse_text_tool_calls(tag, &valid);
        assert_eq!(c1.len(), 1);
        assert_eq!(c1[0].name, "workspace_write");

        let fenced = "```json\n{\"name\":\"workspace_edit\",\"arguments\":{\"path\":\"a.py\",\"old_text\":\"1\",\"new_text\":\"2\"}}\n```";
        let c2 = parse_text_tool_calls(fenced, &valid);
        assert_eq!(c2.len(), 1);
        assert_eq!(c2[0].name, "workspace_edit");

        let bare = r#"{"name":"workspace_write","arguments":{"path":"b.py","content":"x=1"}}"#;
        let c3 = parse_text_tool_calls(bare, &valid);
        assert_eq!(c3.len(), 1);
        assert_eq!(c3[0].name, "workspace_write");

        let invalid = r#"{"name":"rm_rf_everything","arguments":{}}"#;
        assert!(parse_text_tool_calls(invalid, &valid).is_empty());
    }
}
