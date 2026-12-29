use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;

pub const DEFAULT_MODEL: &str = "mimo-v2.6:9b";
pub const DEFAULT_OLLAMA_URL: &str = "http://127.0.0.1:11434";
pub const DEFAULT_NUM_CTX: u32 = 8192;
pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

pub const MODEL_PRESETS: &[(&str, &str)] = &[
    ("qwen3:4b", "Fast · 8 GB (qwen3:4b)"),
    ("qwen2.5-coder:7b", "Coder Fast · 8–12 GB (qwen2.5-coder:7b)"),
    ("mimo-v2.6:9b", "Recommended · 12–16 GB (mimo-v2.6:9b)"),
    ("qwen3.5:9b", "Balanced · 12–16 GB (qwen3.5:9b)"),
    ("qwen2.5-coder:14b", "Coder Strong · 16+ GB (qwen2.5-coder:14b)"),
    ("qwen3:14b", "Strong · 16+ GB (qwen3:14b)"),
    ("qwen3.8:27b", "Heavy · 24 GB (qwen3.8:27b)"),
    ("qwen3.6:35b-coding", "Max Coding · 32+ GB (qwen3.6:35b-coding)"),
];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppConfig {
    pub ollama_url: String,
    pub model: String,
    pub trust_ai: bool,
    pub image_api_url: String,
    pub num_ctx: u32,
    pub last_folder: Option<String>,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            ollama_url: DEFAULT_OLLAMA_URL.to_string(),
            model: DEFAULT_MODEL.to_string(),
            trust_ai: false,
            image_api_url: String::new(),
            num_ctx: DEFAULT_NUM_CTX,
            last_folder: None,
        }
    }
}

impl AppConfig {
    fn config_path() -> Option<PathBuf> {
        dirs::config_dir().map(|d| d.join("CodeHelper").join("config.json"))
    }

    pub fn load() -> Self {
        let Some(path) = Self::config_path() else {
            return Self::default();
        };
        let Ok(raw) = fs::read_to_string(&path) else {
            return Self::default();
        };
        let mut cfg: Self = serde_json::from_str(&raw).unwrap_or_default();
        if cfg.ollama_url.trim().is_empty() {
            cfg.ollama_url = DEFAULT_OLLAMA_URL.to_string();
        }
        if cfg.model.trim().is_empty() {
            cfg.model = DEFAULT_MODEL.to_string();
        }
        if cfg.num_ctx < 2048 {
            cfg.num_ctx = DEFAULT_NUM_CTX;
        }
        cfg
    }

    pub fn save(&self) {
        if let Some(path) = Self::config_path() {
            if let Some(parent) = path.parent() {
                let _ = fs::create_dir_all(parent);
            }
            if let Ok(json) = serde_json::to_string_pretty(self) {
                let _ = fs::write(path, json);
            }
        }
    }

    pub fn default_workspace() -> PathBuf {
        dirs::data_local_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("CodeHelper")
            .join("workspace")
    }

    pub fn active_workspace(&self) -> PathBuf {
        if let Some(ref folder) = self.last_folder {
            let p = PathBuf::from(folder);
            if p.is_dir() {
                return p;
            }
        }
        let ws = Self::default_workspace();
        let _ = fs::create_dir_all(&ws);
        ws
    }
}
