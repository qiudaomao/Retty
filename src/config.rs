use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;
use uuid::Uuid;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostConfig {
    pub id: String,
    pub label: String,
    /// `local://`, `unix:///...`, `https://...`, `http://...`, or `ssh://[user@]host[:port]`
    pub url: String,
    #[serde(default)]
    pub icon: Option<String>,
}

impl HostConfig {
    pub fn new(label: impl Into<String>, url: impl Into<String>) -> Self {
        let raw_url = url.into();
        let normalized = normalize_host_url(&raw_url).unwrap_or(raw_url);
        let lbl = label.into();
        let label = if lbl.trim().is_empty() {
            host_label_from(&normalized)
        } else {
            lbl.trim().to_string()
        };
        Self {
            id: Uuid::new_v4().to_string(),
            label,
            url: normalized,
            icon: None,
        }
    }

    pub fn local_default() -> Self {
        Self {
            id: "local".to_string(),
            label: if cfg!(target_os = "macos") {
                "This Mac".to_string()
            } else if cfg!(target_os = "windows") {
                "This PC".to_string()
            } else {
                "Local".to_string()
            },
            url: "local://".to_string(),
            icon: Some("laptop".to_string()),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AppConfig {
    #[serde(default)]
    pub hosts: Vec<HostConfig>,
    #[serde(default = "default_theme")]
    pub theme: String,
    #[serde(default = "default_font_size")]
    pub font_size: f32,
    #[serde(default = "default_font_family")]
    pub font_family: String,
    #[serde(default = "default_true")]
    pub sidebar_open: bool,
}

fn default_theme() -> String {
    "rex-dark".to_string()
}

fn default_font_size() -> f32 {
    13.0
}

fn default_font_family() -> String {
    if cfg!(target_os = "macos") {
        "Menlo".to_string()
    } else if cfg!(target_os = "windows") {
        "Consolas".to_string()
    } else {
        "monospace".to_string()
    }
}

fn default_true() -> bool {
    true
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            hosts: vec![HostConfig::local_default()],
            theme: default_theme(),
            font_size: default_font_size(),
            font_family: default_font_family(),
            sidebar_open: true,
        }
    }
}

impl AppConfig {
    pub fn config_path() -> PathBuf {
        let base = dirs::config_dir().unwrap_or_else(|| PathBuf::from("."));
        base.join("retty").join("config.json")
    }

    pub fn load() -> Self {
        let path = Self::config_path();
        if let Ok(text) = fs::read_to_string(&path) {
            if let Ok(mut cfg) = serde_json::from_str::<Self>(&text) {
                if cfg.hosts.is_empty() {
                    cfg.hosts.push(HostConfig::local_default());
                }
                return cfg;
            }
        }
        let cfg = Self::default();
        let _ = cfg.save();
        cfg
    }

    pub fn save(&self) -> anyhow::Result<()> {
        let path = Self::config_path();
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_string_pretty(self)?;
        fs::write(path, json)?;
        Ok(())
    }
}

/// Normalize a host address into `local://`, `unix://...`, `https://...`, `http://...`, or `ssh://...`.
pub fn normalize_host_url(input: &str) -> Result<String, String> {
    let trimmed = input.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return Err("Enter a host address".into());
    }
    if trimmed.eq_ignore_ascii_case("local") || trimmed.eq_ignore_ascii_case("local://") {
        return Ok("local://".into());
    }
    if trimmed.to_ascii_lowercase().starts_with("unix://") {
        return Ok(trimmed.to_string());
    }
    if trimmed.to_ascii_lowercase().starts_with("ssh://") {
        let rest = &trimmed[6..];
        if rest.is_empty() || rest.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Err("Invalid ssh:// address (use ssh://user@host or ssh://alias)".into());
        }
        if rest.starts_with('@') || rest.ends_with('@') || rest.contains('/') {
            return Err("Invalid ssh:// address (use ssh://user@host[:port])".into());
        }
        return Ok(format!("ssh://{rest}"));
    }
    let with_scheme = if trimmed.contains("://") {
        if let Some(r) = trimmed.strip_prefix("wss://").or_else(|| trimmed.strip_prefix("WSS://")) {
            format!("https://{r}")
        } else if let Some(r) = trimmed.strip_prefix("ws://").or_else(|| trimmed.strip_prefix("WS://")) {
            format!("http://{r}")
        } else {
            trimmed.to_string()
        }
    } else {
        format!("https://{trimmed}")
    };
    let parsed = url::Url::parse(&with_scheme).map_err(|_| format!("Not a valid address: {input}"))?;
    match parsed.scheme() {
        "https" | "http" => {
            let host = parsed.host_str().ok_or_else(|| format!("Missing host name: {input}"))?;
            let port = parsed.port().map(|p| format!(":{p}")).unwrap_or_default();
            Ok(format!("{}://{}{}", parsed.scheme(), host, port))
        }
        other => Err(format!("Unsupported scheme: {other}:// (use https://, http://, ssh://, or local://)")),
    }
}

pub fn host_label_from(url: &str) -> String {
    if url.starts_with("local://") {
        return if cfg!(target_os = "macos") { "This Mac" } else { "Local" }.to_string();
    }
    let after_scheme = url.split_once("://").map(|(_, r)| r).unwrap_or(url);
    let after_at = after_scheme.rsplit_once('@').map(|(_, r)| r).unwrap_or(after_scheme);
    let host = after_at.trim_start_matches('[').split(']').next().unwrap_or(after_at);
    host.split('.').next().unwrap_or(host).split(':').next().unwrap_or(host).to_string()
}

pub fn urls_to_try(url: &str) -> Vec<String> {
    if url.starts_with("https://") {
        let after = &url[8..];
        let has_port = after.rsplit_once(']').map(|(_, r)| r.contains(':')).unwrap_or_else(|| after.contains(':'));
        if !has_port {
            return vec![url.to_string(), format!("{url}:7297")];
        }
    }
    vec![url.to_string()]
}
