use crate::config::{AppConfig, APP_VERSION, MODEL_PRESETS};
use crate::ollama::{
    check_latest_release, fetch_installed_models, run_agent_turn, AgentEvent, AgentRequest,
    ApprovalDecision, ApprovalRequest,
};
use crate::tools::UndoSnapshot;
use eframe::egui::{self, Color32, Rounding, Frame, Margin, RichText, Stroke};
use serde_json::{json, Value};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::Arc;
use std::thread;

// Exact user palette: dark charcoal, terracotta accent, soft ivory text
const BG: Color32 = Color32::from_rgb(0x26, 0x26, 0x24);
const SURFACE: Color32 = Color32::from_rgb(0x1e, 0x1e, 0x1c);
const CARD_ASSISTANT: Color32 = Color32::from_rgb(0x2d, 0x2d, 0x2a);
const CARD_USER: Color32 = Color32::from_rgb(0x33, 0x2d, 0x2a);
const BORDER: Color32 = Color32::from_rgb(0x3a, 0x3a, 0x36);
const ACCENT: Color32 = Color32::from_rgb(0xc0, 0x8a, 0x70);
const TEXT: Color32 = Color32::from_rgb(0xe8, 0xe6, 0xdf);
const MUTED: Color32 = Color32::from_rgb(0x9e, 0x9b, 0x93);
const OK_COLOR: Color32 = Color32::from_rgb(0x7c, 0xb3, 0x82);
const ERR_COLOR: Color32 = Color32::from_rgb(0xd4, 0x7a, 0x72);

#[derive(Debug, Clone)]
struct ToolPill {
    summary: String,
    done: bool,
    ok: bool,
}

#[derive(Debug, Clone)]
struct ChatMessage {
    is_user: bool,
    text: String,
    thinking: String,
    tools: Vec<ToolPill>,
}

#[derive(Debug, Clone)]
struct Attachment {
    name: String,
    content: String,
}

pub struct CodeHelperApp {
    config: AppConfig,
    messages: Vec<ChatMessage>,
    input: String,
    attachments: Vec<Attachment>,
    terminal_lines: Vec<String>,
    show_terminal: bool,
    show_settings: bool,
    installed_models: Vec<String>,
    models_status: String,
    update_available: Option<String>,
    last_undo: Option<UndoSnapshot>,
    pending_approval: Option<ApprovalRequest>,
    agent_rx: Option<Receiver<AgentEvent>>,
    cancel_flag: Arc<AtomicBool>,
    is_busy: bool,
    status_note: Option<String>,
    models_rx: Option<Receiver<Result<Vec<String>, String>>>,
    update_rx: Option<Receiver<Option<String>>>,
}

impl CodeHelperApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        apply_theme(&cc.egui_ctx);
        let config = AppConfig::load();
        let mut app = Self {
            config,
            messages: Vec::new(),
            input: String::new(),
            attachments: Vec::new(),
            terminal_lines: Vec::new(),
            show_terminal: false,
            show_settings: false,
            installed_models: Vec::new(),
            models_status: String::new(),
            update_available: None,
            last_undo: None,
            pending_approval: None,
            agent_rx: None,
            cancel_flag: Arc::new(AtomicBool::new(false)),
            is_busy: false,
            status_note: None,
            models_rx: None,
            update_rx: None,
        };
        app.refresh_installed_models();
        app.start_update_check();
        app
    }

    fn refresh_installed_models(&mut self) {
        let url = self.config.ollama_url.clone();
        let (tx, rx) = mpsc::channel();
        self.models_rx = Some(rx);
        self.models_status = "Checking…".to_string();
        thread::spawn(move || {
            let _ = tx.send(fetch_installed_models(&url));
        });
    }

    fn start_update_check(&mut self) {
        let (tx, rx) = mpsc::channel();
        self.update_rx = Some(rx);
        thread::spawn(move || {
            let _ = tx.send(check_latest_release(APP_VERSION));
        });
    }

    fn active_folder_label(&self) -> String {
        let ws = self.config.active_workspace();
        ws.file_name()
            .and_then(|n| n.to_str())
            .map(|s| s.to_string())
            .unwrap_or_else(|| ws.display().to_string())
    }

    fn pick_folder(&mut self) {
        if let Some(folder) = rfd::FileDialog::new().pick_folder() {
            self.config.last_folder = Some(folder.display().to_string());
            self.config.save();
            self.status_note = Some(format!("Opened folder: {}", folder.display()));
        }
    }

    fn attach_files(&mut self) {
        if let Some(paths) = rfd::FileDialog::new().pick_files() {
            for path in paths {
                let name = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("file")
                    .to_string();
                match fs::read_to_string(&path) {
                    Ok(content) => {
                        self.attachments.push(Attachment { name, content });
                    }
                    Err(_) => {
                        self.status_note = Some(format!("Skipped non-text file: {name}"));
                    }
                }
            }
        }
    }

    fn send_prompt(&mut self) {
        let trimmed = self.input.trim().to_string();
        if (trimmed.is_empty() && self.attachments.is_empty()) || self.is_busy {
            return;
        }

        let mut full_prompt = trimmed.clone();
        if !self.attachments.is_empty() {
            let mut att_block = String::new();
            for a in &self.attachments {
                att_block.push_str(&format!("\n\nAttached file `{}`:\n```\n{}\n```", a.name, a.content));
            }
            full_prompt.push_str(&att_block);
        }

        let display_text = if self.attachments.is_empty() {
            trimmed.clone()
        } else {
            let names: Vec<String> = self.attachments.iter().map(|a| a.name.clone()).collect();
            format!("{trimmed}\n[Attached: {}]", names.join(", "))
        };

        self.messages.push(ChatMessage {
            is_user: true,
            text: display_text,
            thinking: String::new(),
            tools: Vec::new(),
        });
        self.messages.push(ChatMessage {
            is_user: false,
            text: String::new(),
            thinking: String::new(),
            tools: Vec::new(),
        });

        // Build clean history for Ollama (latest user turn includes attachment contents)
        let mut history: Vec<Value> = self
            .messages
            .iter()
            .take(self.messages.len().saturating_sub(2))
            .map(|m| {
                json!({
                    "role": if m.is_user { "user" } else { "assistant" },
                    "content": m.text
                })
            })
            .collect();
        history.push(json!({ "role": "user", "content": full_prompt }));

        self.input.clear();
        self.attachments.clear();
        self.status_note = None;
        self.is_busy = true;
        self.pending_approval = None;
        self.cancel_flag = Arc::new(AtomicBool::new(false));

        let (tx, rx) = mpsc::channel();
        self.agent_rx = Some(rx);

        let req = AgentRequest {
            ollama_url: self.config.ollama_url.clone(),
            model: self.config.model.clone(),
            num_ctx: self.config.num_ctx,
            trust_ai: self.config.trust_ai,
            image_api_url: self.config.image_api_url.clone(),
            workspace_root: self.config.active_workspace(),
            history,
            user_prompt: full_prompt,
            cancel: self.cancel_flag.clone(),
        };
        thread::spawn(move || run_agent_turn(req, tx));
    }

    fn undo_last_turn(&mut self) {
        if let Some(snap) = self.last_undo.take() {
            let root: PathBuf = self.config.active_workspace();
            let (restored, removed) = snap.restore_all(&root);
            self.status_note = Some(format!(
                "Undid last turn: {restored} restored, {removed} removed."
            ));
        } else {
            self.status_note = Some("No disk edits from the last turn to undo.".to_string());
        }
    }

    fn poll_background(&mut self, ctx: &egui::Context) {
        if let Some(rx) = &self.models_rx {
            if let Ok(res) = rx.try_recv() {
                match res {
                    Ok(models) => {
                        self.models_status = format!("{} installed", models.len());
                        self.installed_models = models;
                    }
                    Err(e) => {
                        self.models_status = format!("Offline ({e})");
                    }
                }
                self.models_rx = None;
            }
        }

        if let Some(rx) = &self.update_rx {
            if let Ok(tag) = rx.try_recv() {
                self.update_available = tag;
                self.update_rx = None;
            }
        }

        let mut events = Vec::new();
        if let Some(rx) = &self.agent_rx {
            while let Ok(ev) = rx.try_recv() {
                events.push(ev);
            }
        }
        for ev in events {
            match ev {
                AgentEvent::ThinkingChunk(t) => {
                    if let Some(msg) = self.messages.last_mut() {
                        if !msg.is_user {
                            msg.thinking.push_str(&t);
                        }
                    }
                }
                AgentEvent::TextChunk(c) => {
                    if let Some(msg) = self.messages.last_mut() {
                        if !msg.is_user {
                            msg.text.push_str(&c);
                        }
                    }
                }
                AgentEvent::ResetDraft => {
                    if let Some(msg) = self.messages.last_mut() {
                        if !msg.is_user {
                            msg.text.clear();
                            msg.thinking.clear();
                        }
                    }
                }
                AgentEvent::ToolStart { name: _, summary } => {
                    if let Some(msg) = self.messages.last_mut() {
                        if !msg.is_user {
                            msg.tools.push(ToolPill {
                                summary,
                                done: false,
                                ok: true,
                            });
                        }
                    }
                }
                AgentEvent::ToolDone {
                    name: _,
                    ok,
                    summary,
                } => {
                    if let Some(msg) = self.messages.last_mut() {
                        if !msg.is_user {
                            if let Some(last) = msg.tools.iter_mut().rev().find(|p| !p.done) {
                                last.done = true;
                                last.ok = ok;
                                last.summary = summary;
                            } else {
                                msg.tools.push(ToolPill {
                                    summary,
                                    done: true,
                                    ok,
                                });
                            }
                        }
                    }
                }
                AgentEvent::TerminalLine(line) => {
                    self.terminal_lines.push(line);
                    if self.terminal_lines.len() > 500 {
                        let drop_n = self.terminal_lines.len() - 500;
                        self.terminal_lines.drain(0..drop_n);
                    }
                    self.show_terminal = true;
                }
                AgentEvent::ApprovalNeeded(req) => {
                    self.pending_approval = Some(req);
                }
                AgentEvent::UndoReady(snap) => {
                    self.last_undo = Some(snap);
                }
                AgentEvent::Finished { error, cancelled } => {
                    self.is_busy = false;
                    self.pending_approval = None;
                    self.agent_rx = None;
                    if let Some(err) = error {
                        self.status_note = Some(err);
                    } else if cancelled {
                        self.status_note = Some("Stopped.".to_string());
                    }
                }
            }
        }

        if self.is_busy || self.models_rx.is_some() || self.update_rx.is_some() {
            ctx.request_repaint_after(std::time::Duration::from_millis(33));
        }
    }

    fn render_top_bar(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::top("top_bar")
            .frame(
                Frame::none()
                    .fill(SURFACE)
                    .stroke(Stroke::new(1.0, BORDER))
                    .inner_margin(Margin::symmetric(12.0, 8.0)),
            )
            .show(ctx, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        RichText::new("Code Helper")
                            .strong()
                            .size(16.0)
                            .color(ACCENT),
                    );
                    ui.separator();

                    let folder_lbl = format!("Folder: {}", self.active_folder_label());
                    if ui
                        .button(RichText::new(folder_lbl).color(TEXT).size(12.5))
                        .on_hover_text(self.config.active_workspace().display().to_string())
                        .clicked()
                    {
                        self.pick_folder();
                    }

                    // Model picker dropdown (presets + live installed models)
                    egui::ComboBox::from_id_salt("model_picker")
                        .selected_text(RichText::new(&self.config.model).color(TEXT).size(12.5))
                        .width(210.0)
                        .show_ui(ui, |ui| {
                            ui.label(RichText::new("Recommended Presets").color(MUTED).size(11.0));
                            for (id, label) in MODEL_PRESETS {
                                let sel = self.config.model == *id;
                                if ui.selectable_label(sel, *label).clicked() {
                                    self.config.model = (*id).to_string();
                                    self.config.save();
                                }
                            }
                            if !self.installed_models.is_empty() {
                                ui.separator();
                                ui.label(RichText::new("Installed in Ollama").color(MUTED).size(11.0));
                                for m in &self.installed_models {
                                    let sel = self.config.model == *m;
                                    if ui.selectable_label(sel, m).clicked() {
                                        self.config.model = m.clone();
                                        self.config.save();
                                    }
                                }
                            }
                        });

                    if ui
                        .button(RichText::new("↻").color(MUTED).size(13.0))
                        .on_hover_text(format!("Refresh Ollama models ({})", self.models_status))
                        .clicked()
                    {
                        self.refresh_installed_models();
                    }

                    let trust_lbl = if self.config.trust_ai {
                        "Trust AI: On"
                    } else {
                        "Trust AI: Off"
                    };
                    let trust_btn = egui::Button::new(
                        RichText::new(trust_lbl)
                            .size(12.5)
                            .color(if self.config.trust_ai { SURFACE } else { TEXT }),
                    )
                    .fill(if self.config.trust_ai { ACCENT } else { CARD_ASSISTANT })
                    .stroke(Stroke::new(1.0, if self.config.trust_ai { ACCENT } else { BORDER }));
                    if ui
                        .add(trust_btn)
                        .on_hover_text("When On, skips Allow/Deny prompts for commands and deletes")
                        .clicked()
                    {
                        self.config.trust_ai = !self.config.trust_ai;
                        self.config.save();
                    }

                    let undo_enabled = self.last_undo.is_some() && !self.is_busy;
                    if ui
                        .add_enabled(undo_enabled, egui::Button::new("Undo"))
                        .on_hover_text("Restore or remove files touched in the last turn")
                        .clicked()
                    {
                        self.undo_last_turn();
                    }

                    let term_lbl = if self.show_terminal {
                        "Hide Terminal"
                    } else {
                        "Terminal"
                    };
                    if ui.button(term_lbl).clicked() {
                        self.show_terminal = !self.show_terminal;
                    }

                    if ui.button("Settings").clicked() {
                        self.show_settings = !self.show_settings;
                    }

                    if let Some(ref tag) = self.update_available {
                        ui.label(
                            RichText::new(format!("Update {tag} available"))
                                .color(ACCENT)
                                .size(11.5),
                        );
                    }
                });
            });
    }

    fn render_bottom_composer(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::bottom("composer")
            .frame(
                Frame::none()
                    .fill(SURFACE)
                    .stroke(Stroke::new(1.0, BORDER))
                    .inner_margin(Margin::symmetric(12.0, 10.0)),
            )
            .show(ctx, |ui| {
                if let Some(ref note) = self.status_note {
                    ui.label(RichText::new(note).color(MUTED).size(11.5));
                    ui.add_space(4.0);
                }

                if !self.attachments.is_empty() {
                    ui.horizontal_wrapped(|ui| {
                        let mut remove_idx = None;
                        for (i, att) in self.attachments.iter().enumerate() {
                            Frame::none()
                                .fill(CARD_ASSISTANT)
                                .stroke(Stroke::new(1.0, BORDER))
                                .rounding(Rounding::same(6.0))
                                .inner_margin(Margin::symmetric(6.0, 2.0))
                                .show(ui, |ui| {
                                    ui.horizontal(|ui| {
                                        ui.label(RichText::new(&att.name).size(11.5).color(TEXT));
                                        if ui.small_button("×").clicked() {
                                            remove_idx = Some(i);
                                        }
                                    });
                                });
                        }
                        if let Some(i) = remove_idx {
                            self.attachments.remove(i);
                        }
                    });
                    ui.add_space(4.0);
                }

                ui.horizontal(|ui| {
                    if ui
                        .add_sized([32.0, 36.0], egui::Button::new(RichText::new("+").size(18.0)))
                        .on_hover_text("Attach code or text files")
                        .clicked()
                    {
                        self.attach_files();
                    }

                    let avail = (ui.available_width() - 84.0).max(160.0);
                    let resp = ui.add_sized(
                        [avail, 48.0],
                        egui::TextEdit::multiline(&mut self.input)
                            .hint_text("Ask Code Helper to build, edit, or fix files…")
                            .desired_rows(2)
                            .frame(true),
                    );
                    let enter_send = resp.has_focus()
                        && ui.input(|i| i.key_pressed(egui::Key::Enter) && !i.modifiers.shift);
                    if enter_send && !self.is_busy {
                        self.input = self.input.trim_end_matches('\n').to_string();
                        self.send_prompt();
                    }

                    if self.is_busy {
                        if ui
                            .add_sized(
                                [72.0, 36.0],
                                egui::Button::new(RichText::new("Stop").color(TEXT))
                                    .fill(ERR_COLOR),
                            )
                            .clicked()
                        {
                            self.cancel_flag.store(true, Ordering::Relaxed);
                        }
                    } else if ui
                        .add_sized(
                            [72.0, 36.0],
                            egui::Button::new(RichText::new("Send").color(SURFACE).strong())
                                .fill(ACCENT),
                        )
                        .clicked()
                    {
                        self.send_prompt();
                    }
                });
            });
    }

    fn render_terminal_drawer(&mut self, ctx: &egui::Context) {
        if !self.show_terminal {
            return;
        }
        egui::TopBottomPanel::bottom("terminal_drawer")
            .resizable(true)
            .default_height(150.0)
            .frame(
                Frame::none()
                    .fill(Color32::from_rgb(0x16, 0x16, 0x14))
                    .stroke(Stroke::new(1.0, BORDER))
                    .inner_margin(Margin::symmetric(10.0, 6.0)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Terminal Output").color(ACCENT).size(12.0).strong());
                    if ui.small_button("Clear").clicked() {
                        self.terminal_lines.clear();
                    }
                });
                egui::ScrollArea::vertical()
                    .stick_to_bottom(true)
                    .show(ui, |ui| {
                        for line in &self.terminal_lines {
                            ui.label(
                                RichText::new(line)
                                    .monospace()
                                    .size(11.5)
                                    .color(TEXT),
                            );
                        }
                    });
            });
    }

    fn render_settings_window(&mut self, ctx: &egui::Context) {
        if !self.show_settings {
            return;
        }
        let mut open = self.show_settings;
        egui::Window::new("Settings")
            .open(&mut open)
            .resizable(false)
            .collapsible(false)
            .default_width(380.0)
            .show(ctx, |ui| {
                ui.label(RichText::new("Ollama URL").color(MUTED).size(12.0));
                ui.text_edit_singleline(&mut self.config.ollama_url);
                ui.add_space(6.0);

                ui.label(RichText::new("Default Model").color(MUTED).size(12.0));
                ui.text_edit_singleline(&mut self.config.model);
                ui.add_space(6.0);

                ui.checkbox(&mut self.config.trust_ai, "Trust AI (skip prompts)");
                ui.add_space(6.0);

                ui.label(
                    RichText::new("Image API URL (optional Stable Diffusion WebUI)")
                        .color(MUTED)
                        .size(12.0),
                );
                ui.add(
                    egui::TextEdit::singleline(&mut self.config.image_api_url)
                        .hint_text("http://127.0.0.1:7860"),
                );
                ui.add_space(6.0);

                ui.label(RichText::new("Context size (num_ctx)").color(MUTED).size(12.0));
                ui.add(egui::Slider::new(&mut self.config.num_ctx, 2048..=32768).step_by(1024.0));
                ui.add_space(10.0);

                ui.horizontal(|ui| {
                    if ui
                        .add(egui::Button::new(RichText::new("Save").color(SURFACE)).fill(ACCENT))
                        .clicked()
                    {
                        self.config.save();
                        self.refresh_installed_models();
                        self.show_settings = false;
                    }
                    if ui.button("Close").clicked() {
                        self.show_settings = false;
                    }
                });
            });
        self.show_settings = open;
    }
}

impl eframe::App for CodeHelperApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll_background(ctx);
        self.render_top_bar(ctx);
        self.render_bottom_composer(ctx);
        self.render_terminal_drawer(ctx);
        self.render_settings_window(ctx);

        egui::CentralPanel::default()
            .frame(Frame::none().fill(BG).inner_margin(Margin::symmetric(16.0, 12.0)))
            .show(ctx, |ui| {
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .stick_to_bottom(true)
                    .show(ui, |ui| {
                        if self.messages.is_empty() {
                            ui.add_space(40.0);
                            ui.vertical_centered(|ui| {
                                ui.label(
                                    RichText::new("Code Helper")
                                        .size(26.0)
                                        .strong()
                                        .color(ACCENT),
                                );
                                ui.add_space(6.0);
                                ui.label(
                                    RichText::new(
                                        "Native Rust coding agent — open a folder and describe what to build or fix.",
                                    )
                                    .color(MUTED)
                                    .size(13.5),
                                );
                            });
                        }

                        for (idx, msg) in self.messages.iter().enumerate() {
                            let bg = if msg.is_user { CARD_USER } else { CARD_ASSISTANT };
                            Frame::none()
                                .fill(bg)
                                .stroke(Stroke::new(1.0, BORDER))
                                .rounding(Rounding::same(10.0))
                                .inner_margin(Margin::symmetric(14.0, 10.0))
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    ui.label(
                                        RichText::new(if msg.is_user { "You" } else { "Code Helper" })
                                            .size(11.5)
                                            .strong()
                                            .color(if msg.is_user { MUTED } else { ACCENT }),
                                    );
                                    ui.add_space(4.0);

                                    if !msg.thinking.is_empty() {
                                        egui::CollapsingHeader::new(
                                            RichText::new("Thinking").color(MUTED).size(12.0),
                                        )
                                        .id_salt(format!("think_{idx}"))
                                        .default_open(msg.text.is_empty())
                                        .show(ui, |ui| {
                                            ui.label(
                                                RichText::new(&msg.thinking)
                                                    .italics()
                                                    .size(12.0)
                                                    .color(MUTED),
                                            );
                                        });
                                        ui.add_space(4.0);
                                    }

                                    if !msg.tools.is_empty() {
                                        ui.horizontal_wrapped(|ui| {
                                            for pill in &msg.tools {
                                                let col = if !pill.done {
                                                    ACCENT
                                                } else if pill.ok {
                                                    OK_COLOR
                                                } else {
                                                    ERR_COLOR
                                                };
                                                Frame::none()
                                                    .fill(SURFACE)
                                                    .stroke(Stroke::new(1.0, col))
                                                    .rounding(Rounding::same(12.0))
                                                    .inner_margin(Margin::symmetric(8.0, 2.0))
                                                    .show(ui, |ui| {
                                                        ui.label(
                                                            RichText::new(&pill.summary)
                                                                .size(11.0)
                                                                .color(col),
                                                        );
                                                    });
                                            }
                                        });
                                        ui.add_space(4.0);
                                    }

                                    if !msg.text.is_empty() {
                                        ui.label(RichText::new(&msg.text).color(TEXT).size(13.5));
                                    } else if !msg.is_user && self.is_busy && idx + 1 == self.messages.len() {
                                        ui.label(RichText::new("Working…").color(MUTED).italics());
                                    }
                                });
                            ui.add_space(8.0);
                        }

                        // Inline Allow / Deny / Trust AI confirmation card
                        if let Some(req) = self.pending_approval.clone() {
                            Frame::none()
                                .fill(SURFACE)
                                .stroke(Stroke::new(1.5, ACCENT))
                                .rounding(Rounding::same(10.0))
                                .inner_margin(Margin::symmetric(14.0, 12.0))
                                .show(ui, |ui| {
                                    ui.label(
                                        RichText::new(format!("Allow {}?", req.tool_name))
                                            .strong()
                                            .color(ACCENT),
                                    );
                                    ui.add_space(4.0);
                                    ui.label(RichText::new(&req.detail).monospace().size(11.5).color(TEXT));
                                    ui.add_space(8.0);
                                    ui.horizontal(|ui| {
                                        if ui
                                            .add(
                                                egui::Button::new(RichText::new("Allow once").color(SURFACE))
                                                    .fill(ACCENT),
                                            )
                                            .clicked()
                                        {
                                            let _ = req.reply_tx.send(ApprovalDecision::AllowOnce);
                                            self.pending_approval = None;
                                        }
                                        if ui.button("Trust AI (skip prompts)").clicked() {
                                            self.config.trust_ai = true;
                                            self.config.save();
                                            let _ = req.reply_tx.send(ApprovalDecision::TrustAi);
                                            self.pending_approval = None;
                                        }
                                        if ui.button("Deny").clicked() {
                                            let _ = req.reply_tx.send(ApprovalDecision::Deny);
                                            self.pending_approval = None;
                                        }
                                    });
                                });
                            ui.add_space(8.0);
                        }
                    });
            });
    }
}

fn apply_theme(ctx: &egui::Context) {
    let mut visuals = egui::Visuals::dark();
    visuals.window_fill = BG;
    visuals.panel_fill = BG;
    visuals.faint_bg_color = SURFACE;
    visuals.extreme_bg_color = SURFACE;
    visuals.override_text_color = Some(TEXT);
    visuals.selection.bg_fill = ACCENT.linear_multiply(0.35);
    visuals.selection.stroke = Stroke::new(1.0, ACCENT);
    visuals.widgets.noninteractive.bg_fill = CARD_ASSISTANT;
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0, BORDER);
    visuals.widgets.inactive.bg_fill = CARD_ASSISTANT;
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0, BORDER);
    visuals.widgets.hovered.bg_fill = Color32::from_rgb(0x38, 0x36, 0x33);
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0, ACCENT);
    visuals.widgets.active.bg_fill = ACCENT.linear_multiply(0.25);
    visuals.widgets.active.bg_stroke = Stroke::new(1.0, ACCENT);
    ctx.set_visuals(visuals);
}
