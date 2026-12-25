use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use uuid::Uuid;

/// Backend daemon protocol for a configured host.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum HostBackend {
    #[default]
    Rex,
    HerdrCore,
}

/// Default keyboard shortcut preset on Windows/Linux.
/// - `Rex`: Matches Rex Windows defaults (`Ctrl+Shift+...` / `Ctrl+...`).
/// - `Alt`: Replaces macOS `Cmd` with `Alt` (`Alt+T`, `Alt+W`, `Alt+1..9`, `Alt+C/V`) to avoid
///   terminal `Ctrl` conflicts and keep muscle memory consistent with macOS.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WindowsShortcutPreset {
    #[default]
    Rex,
    Alt,
}

/// One hop in an OpenSSH ProxyJump (`-J`) chain, with an optional per-hop password.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct JumpHopConfig {
    /// OpenSSH jump hop spec, e.g. `user@bastion`, `bastion:2222`, or an `~/.ssh/config` alias.
    pub host: String,
    /// Optional SSH password for this hop. When `None`, key / `ssh-agent` / `~/.ssh/config` is used.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostConfig {
    pub id: String,
    pub label: String,
    /// `local://`, `unix:///...`, `https://...`, `http://...`, or `ssh://[user@]host[:port]`
    pub url: String,
    /// Optional backup/fallback connection URL for the same server (e.g. Tailscale `https://...ts.net`
    /// or `ssh://tailscale-host` when the primary LAN SSH/WS address is unreachable).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup_url: Option<String>,
    #[serde(default)]
    pub backend: HostBackend,
    /// Optional OpenSSH ProxyJump (`-J`) spec, e.g. `user@bastion` or `hop1,hop2`.
    /// Kept in sync with `jump_hops` for backward compatibility and URL transport routing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jump_host: Option<String>,
    /// Structured multi-hop jump chain with optional per-hop SSH passwords.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub jump_hops: Vec<JumpHopConfig>,
    /// Optional SSH password for the final target host (`ssh://` password / keyboard-interactive auth).
    /// When `None` (and no jump hop has a password), OpenSSH uses key / `ssh-agent` / `~/.ssh/config` in `BatchMode=yes`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssh_password: Option<String>,
    #[serde(default)]
    pub icon: Option<String>,
    /// Set when the user explicitly confirms adding a duplicate host with the same protocol,
    /// address, and jump chain ("Add Anyway"), so startup/sync deduplication keeps it intact.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub allow_duplicate: bool,
}

impl HostConfig {
    #[allow(dead_code)]
    pub fn new(label: impl Into<String>, url: impl Into<String>) -> Self {
        Self::new_with_backend(label, url, HostBackend::Rex)
    }

    pub fn new_with_backend(
        label: impl Into<String>,
        url: impl Into<String>,
        backend: HostBackend,
    ) -> Self {
        Self::new_full(label, url, backend, None)
    }

    pub fn new_full(
        label: impl Into<String>,
        url: impl Into<String>,
        backend: HostBackend,
        jump_host: Option<String>,
    ) -> Self {
        let raw_url = url.into();
        let (raw_base, inline_jump) = split_inline_jump(&raw_url);
        let normalized =
            normalize_host_url_for_backend(&raw_base, backend).unwrap_or(raw_base);
        let resolved_jump = jump_host
            .and_then(|j| normalize_jump_host(&j).ok().flatten())
            .or_else(|| inline_jump.and_then(|j| normalize_jump_host(&j).ok().flatten()));
        let lbl = label.into();
        let label = if lbl.trim().is_empty() {
            let base = host_label_from(&normalized);
            if backend == HostBackend::HerdrCore && normalized.starts_with("local://") {
                format!("{base} (herdr-core)")
            } else {
                base
            }
        } else {
            lbl.trim().to_string()
        };
        let jump_hops = resolved_jump
            .as_deref()
            .map(|j| {
                j.split(',')
                    .filter(|s| !s.trim().is_empty())
                    .map(|s| JumpHopConfig {
                        host: s.trim().to_string(),
                        password: None,
                    })
                    .collect()
            })
            .unwrap_or_default();
        Self {
            id: Uuid::new_v4().to_string(),
            label,
            url: normalized,
            backup_url: None,
            backend,
            jump_host: resolved_jump,
            jump_hops,
            ssh_password: None,
            icon: None,
            allow_duplicate: false,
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
            backup_url: None,
            backend: HostBackend::Rex,
            jump_host: None,
            jump_hops: Vec::new(),
            ssh_password: None,
            icon: Some("laptop".to_string()),
            allow_duplicate: false,
        }
    }

    pub fn local_herdr_core() -> Self {
        Self {
            id: "local-herdr-core".to_string(),
            label: if cfg!(target_os = "macos") {
                "This Mac".to_string()
            } else if cfg!(target_os = "windows") {
                "This PC".to_string()
            } else {
                "Local".to_string()
            },
            url: "local://".to_string(),
            backup_url: None,
            backend: HostBackend::HerdrCore,
            jump_host: None,
            jump_hops: Vec::new(),
            ssh_password: None,
            icon: Some("laptop".to_string()),
            allow_duplicate: false,
        }
    }

    pub fn is_local_rex(&self) -> bool {
        self.backend == HostBackend::Rex && self.url.starts_with("local://")
    }

    pub fn is_local_herdr_core(&self) -> bool {
        self.backend == HostBackend::HerdrCore && self.url.starts_with("local://")
    }

    /// Returns the ordered list of jump hops (preferring `jump_hops`, falling back to legacy `jump_host`).
    pub fn effective_jump_hops(&self) -> Vec<JumpHopConfig> {
        if !self.jump_hops.is_empty() {
            return self
                .jump_hops
                .iter()
                .filter(|h| !h.host.trim().is_empty())
                .cloned()
                .collect();
        }
        self.jump_host
            .as_deref()
            .map(|j| {
                j.split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|s| JumpHopConfig {
                        host: s.to_string(),
                        password: None,
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Effective comma-separated ProxyJump (`-J`) string derived from `jump_hops` or legacy `jump_host`.
    pub fn effective_jump_host_string(&self) -> Option<String> {
        let hops = self.effective_jump_hops();
        if hops.is_empty() {
            None
        } else {
            Some(
                hops.iter()
                    .map(|h| h.host.as_str())
                    .collect::<Vec<_>>()
                    .join(","),
            )
        }
    }

    /// True if either the final target host or any jump hop has a non-empty SSH password configured.
    pub fn has_any_ssh_password(&self) -> bool {
        self.ssh_password.as_deref().is_some_and(|p| !p.is_empty())
            || self
                .jump_hops
                .iter()
                .any(|h| h.password.as_deref().is_some_and(|p| !p.is_empty()))
    }

    /// Returns the transport URL, embedding `?jump=...` for `ssh://` endpoints when jump hops are set.
    pub fn transport_url(&self) -> String {
        let j = self.effective_jump_host_string();
        ssh_url_with_jump(&self.url, j.as_deref())
    }

    /// Returns the normalized optional backup transport URL if configured and distinct from primary.
    pub fn backup_transport_url(&self) -> Option<String> {
        let raw = self.backup_url.as_deref()?.trim();
        if raw.is_empty() {
            return None;
        }
        let (base, inline_jump) = split_inline_jump(raw);
        let normalized =
            normalize_host_url_for_backend(&base, self.backend).unwrap_or(base);
        let resolved_jump = inline_jump.and_then(|j| normalize_jump_host(&j).ok().flatten());
        let full = ssh_url_with_jump(&normalized, resolved_jump.as_deref());
        let primary = self.transport_url();
        if full.eq_ignore_ascii_case(&primary) {
            None
        } else {
            Some(full)
        }
    }

    /// Ordered `(transport_url, is_backup)` candidates to try when connecting to this server:
    /// primary URL variants first, followed by backup URL variants (deduplicated).
    pub fn all_transport_urls(&self) -> Vec<(String, bool)> {
        let mut out: Vec<(String, bool)> = Vec::new();
        for u in urls_to_try(&self.transport_url()) {
            if !out.iter().any(|(existing, _)| existing == &u) {
                out.push((u, false));
            }
        }
        if let Some(backup) = self.backup_transport_url() {
            for u in urls_to_try(&backup) {
                if !out.iter().any(|(existing, _)| existing == &u) {
                    out.push((u, true));
                }
            }
        }
        out
    }

    /// Canonical `(backend, normalized_url, normalized_jump)` identity key used to prevent
    /// duplicate hosts with the same protocol, address/port, and jump chain while still allowing
    /// distinct port-forwarded hosts (`host:2222` vs `host:2223`) and identical internal IPs
    /// reached via different jump bastions.
    pub fn dedupe_key(&self) -> (HostBackend, String, String) {
        let normalized = normalize_host_url_for_backend(&self.url, self.backend)
            .unwrap_or_else(|_| self.url.trim().to_string());
        let jump = self
            .effective_jump_host_string()
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        (
            self.backend,
            normalized.trim().trim_end_matches('/').to_ascii_lowercase(),
            jump,
        )
    }
}

/// Animated glow style around a pane's icon while its process/agent is `working`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum WorkingIconEffect {
    #[default]
    Comet,
    Breathe,
    Off,
}

/// Selectable application icon style for Dock / launcher / taskbar.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum AppIconStyle {
    #[default]
    Classic,
    Triceratops,
    TriceratopsDark,
    TriceratopsLight,
}

impl AppIconStyle {
    pub const ALL: &'static [AppIconStyle] = &[
        AppIconStyle::Classic,
        AppIconStyle::Triceratops,
        AppIconStyle::TriceratopsDark,
        AppIconStyle::TriceratopsLight,
    ];

    pub fn id(self) -> &'static str {
        match self {
            AppIconStyle::Classic => "classic",
            AppIconStyle::Triceratops => "triceratops",
            AppIconStyle::TriceratopsDark => "triceratops-dark",
            AppIconStyle::TriceratopsLight => "triceratops-light",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AppConfig {
    #[serde(default)]
    pub hosts: Vec<HostConfig>,
    /// Appearance mode: `"auto"` (follow OS), `"light"`, or `"dark"`.
    #[serde(default = "default_appearance")]
    pub appearance: String,
    /// Theme used when in Light appearance.
    #[serde(default = "default_light_theme")]
    pub light_theme: String,
    /// Theme used when in Dark appearance.
    #[serde(default = "default_dark_theme")]
    pub dark_theme: String,
    /// Legacy single-theme field kept for backward-compatible migration from older configs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub theme: Option<String>,
    #[serde(default = "default_font_size")]
    pub font_size: f32,
    #[serde(default = "default_font_family")]
    pub font_family: String,
    /// UI language: `"auto"`, `"en"`, or `"zh"`.
    #[serde(default = "default_language")]
    pub language: String,
    #[serde(default = "default_true")]
    pub sidebar_open: bool,
    /// Show tabs vertically inside the sidebar and hide the top horizontal tab bar (disabled by default).
    #[serde(default)]
    pub vertical_tabs: bool,
    /// Phone-style single-pane layout with bottom miniature split-frame strip and horizontal swipe switching.
    #[serde(default)]
    pub phone_mode: bool,
    /// Automatically copy selected terminal text to clipboard when mouse selection ends.
    #[serde(default = "default_true")]
    pub copy_on_select: bool,
    /// Curve each pane card's top-left border smoothly around the floating process/agent icon.
    #[serde(default = "default_true")]
    pub pane_icon_cutout: bool,
    /// Animated light effect around a pane's icon while its process/agent is `working`.
    #[serde(default)]
    pub working_icon_effect: WorkingIconEffect,
    /// Selected application icon style (`classic`, `triceratops`, `triceratops-dark`, `triceratops-light`).
    #[serde(default)]
    pub app_icon: AppIconStyle,
    /// Show detected Git worktrees as collapsible sub-items under each session in the sidebar.
    /// (Pane header branch/worktree badges are always shown.)
    #[serde(default = "default_true")]
    pub show_session_worktrees: bool,
    /// Shortcut preset on Windows/Linux (`"rex"` default or `"alt"` Mac-like).
    #[serde(default)]
    pub windows_shortcut_preset: WindowsShortcutPreset,
    /// Last active workspace selection, restored automatically on restart.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_host_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_window_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_block_id: Option<String>,
    /// User-customized shortcuts keyed by `AppAction::id()` (e.g. `"new_tab" -> ["cmd+t", "ctrl+t"]`).
    /// An empty list `[]` explicitly unbinds a default shortcut.
    /// Backward-compatible with legacy single-string values (`"new_tab": "cmd+t"`).
    #[serde(default, deserialize_with = "deserialize_keybindings")]
    pub keybindings: HashMap<String, Vec<String>>,
    /// Set when the user explicitly removes the auto-detected local `herdr-core` host in Settings,
    /// so Retty respects that choice across restarts unless the user adds it back manually.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub dismissed_local_herdr_core: bool,
    /// GitHub repository (`owner/repo`) used for OTA release update checks.
    #[serde(default = "default_update_repo")]
    pub update_repo: String,
    /// Automatically check GitHub Releases for newer versions on startup.
    #[serde(default = "default_true")]
    pub auto_check_updates: bool,
    /// Ignore TLS certificate / revocation errors when checking or downloading GitHub updates
    /// (useful behind corporate MITM SSL inspection proxies).
    #[serde(default)]
    pub update_ignore_tls_errors: bool,
    /// Optional HTTP(S)/SOCKS proxy URL used when checking or downloading GitHub OTA updates
    /// (e.g. `http://127.0.0.1:7890`). Empty / `None` falls back to system environment proxy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update_proxy: Option<String>,
    /// Optional GitHub PAT for private release repositories (falls back to `GITHUB_TOKEN`/`gh auth token`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub github_token: Option<String>,
    /// Per-host default shell profile ID (e.g. `"cmd"`, `"pwsh"`, `"wsl:Ubuntu"`, `"zsh"`).
    /// Absent => use the backend server's default shell.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub host_default_shells: HashMap<String, String>,
    /// Send a native OS notification when an agent becomes `blocked` (waiting for input/approval)
    /// while Retty is unfocused.
    #[serde(default = "default_true")]
    pub notify_on_blocked: bool,
    /// Send a native OS notification when an agent finishes (`done`) while Retty is unfocused.
    #[serde(default)]
    pub notify_on_done: bool,
    /// Panes persisted in native Agent Chat mode (`"host_id::block_id"`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub agent_chat_panes: Vec<String>,
    /// Automatically switch a pane into native Agent Chat mode when a newly started
    /// supported AI agent (Claude Code, Codex, Antigravity) is detected in that pane.
    #[serde(default)]
    pub auto_switch_agent_chat: bool,
    /// Keep Agent Chat scrolled to the latest reply automatically whenever new messages or
    /// streaming updates arrive.
    #[serde(default = "default_true")]
    pub chat_follow_latest: bool,
    /// Sidebar host CPU/MEM utilization indicator style: `"bars"` (default), `"ring"`, or `"off"`.
    #[serde(default = "default_host_metrics_style")]
    pub host_metrics_style: String,
    /// Window and sidebar backdrop opacity in `[0.50, 1.00]`.
    /// `1.00` switches the native window backdrop to solid opaque (disabling vibrancy / Mica blur).
    #[serde(default = "default_window_opacity")]
    pub window_opacity: f32,
    /// Window and sidebar backdrop Gaussian blur radius in `[0, 80]` px (`0` = no blur / clear).
    /// macOS applies the exact pixel radius; Windows maps to Off / Mica / Acrylic; Linux maps to Off / Blur.
    #[serde(default = "default_window_blur")]
    pub window_blur: u32,
}

pub const WINDOW_OPACITY_MIN: f32 = 0.50;
pub const WINDOW_OPACITY_MAX: f32 = 1.00;
pub const WINDOW_OPACITY_DEFAULT: f32 = 0.90;

pub const WINDOW_BLUR_MIN: u32 = 0;
pub const WINDOW_BLUR_MAX: u32 = 80;
pub const WINDOW_BLUR_DEFAULT: u32 = 20;

pub fn clamp_window_opacity(v: f32) -> f32 {
    if !v.is_finite() {
        return WINDOW_OPACITY_DEFAULT;
    }
    (v.clamp(WINDOW_OPACITY_MIN, WINDOW_OPACITY_MAX) * 100.0).round() / 100.0
}

pub fn clamp_window_blur(v: u32) -> u32 {
    v.clamp(WINDOW_BLUR_MIN, WINDOW_BLUR_MAX)
}

fn default_window_opacity() -> f32 {
    WINDOW_OPACITY_DEFAULT
}

fn default_window_blur() -> u32 {
    WINDOW_BLUR_DEFAULT
}

/// Visual style for the sidebar host CPU & memory utilization meter.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HostMetricsStyle {
    Off,
    Ring,
    #[default]
    Bars,
}

impl HostMetricsStyle {
    pub fn from_str_lossy(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "off" | "none" => Self::Off,
            "ring" | "rings" => Self::Ring,
            _ => Self::Bars,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Ring => "ring",
            Self::Bars => "bars",
        }
    }
}

fn default_host_metrics_style() -> String {
    HostMetricsStyle::Bars.as_str().to_string()
}

fn deserialize_keybindings<'de, D>(deserializer: D) -> Result<HashMap<String, Vec<String>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum OneOrMany {
        One(String),
        Many(Vec<String>),
    }
    let raw = HashMap::<String, OneOrMany>::deserialize(deserializer)?;
    let mut out = HashMap::with_capacity(raw.len());
    for (k, v) in raw {
        let list = match v {
            OneOrMany::One(s) => {
                if s.trim().is_empty() {
                    Vec::new()
                } else {
                    vec![s]
                }
            }
            OneOrMany::Many(vec) => vec
                .into_iter()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect(),
        };
        out.insert(k, list);
    }
    Ok(out)
}

fn default_appearance() -> String {
    "auto".to_string()
}

fn default_light_theme() -> String {
    "rex-light".to_string()
}

fn default_dark_theme() -> String {
    "rex-dark".to_string()
}

fn default_font_size() -> f32 {
    13.0
}

pub fn default_font_family() -> String {
    if cfg!(target_os = "macos") {
        "Menlo".to_string()
    } else if cfg!(target_os = "windows") {
        "Consolas".to_string()
    } else {
        #[cfg(target_os = "linux")]
        {
            static DETECTED_MONO: std::sync::OnceLock<String> = std::sync::OnceLock::new();
            DETECTED_MONO
                .get_or_init(|| {
                    if let Ok(out) = std::process::Command::new("fc-match")
                        .args(["-f", "%{family}", "monospace"])
                        .output()
                    {
                        if out.status.success() {
                            let raw = String::from_utf8_lossy(&out.stdout);
                            if let Some(first) = raw.split(',').next().map(str::trim) {
                                if !first.is_empty() && !first.eq_ignore_ascii_case("monospace") {
                                    return first.to_string();
                                }
                            }
                        }
                    }
                    "Noto Sans Mono".to_string()
                })
                .clone()
        }
        #[cfg(not(target_os = "linux"))]
        {
            "Noto Sans Mono".to_string()
        }
    }
}

fn default_true() -> bool {
    true
}

fn default_language() -> String {
    "auto".to_string()
}

fn default_update_repo() -> String {
    "qiudaomao/Retty".to_string()
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            hosts: vec![HostConfig::local_default()],
            appearance: default_appearance(),
            light_theme: default_light_theme(),
            dark_theme: default_dark_theme(),
            theme: None,
            font_size: default_font_size(),
            font_family: default_font_family(),
            language: default_language(),
            sidebar_open: true,
            vertical_tabs: false,
            phone_mode: false,
            copy_on_select: true,
            pane_icon_cutout: true,
            working_icon_effect: WorkingIconEffect::default(),
            app_icon: AppIconStyle::default(),
            show_session_worktrees: true,
            windows_shortcut_preset: WindowsShortcutPreset::default(),
            last_host_id: None,
            last_session_id: None,
            last_window_id: None,
            last_block_id: None,
            keybindings: HashMap::new(),
            dismissed_local_herdr_core: false,
            update_repo: default_update_repo(),
            auto_check_updates: true,
            update_ignore_tls_errors: false,
            update_proxy: None,
            github_token: None,
            host_default_shells: HashMap::new(),
            notify_on_blocked: true,
            notify_on_done: false,
            agent_chat_panes: Vec::new(),
            auto_switch_agent_chat: false,
            chat_follow_latest: true,
            host_metrics_style: default_host_metrics_style(),
            window_opacity: default_window_opacity(),
            window_blur: default_window_blur(),
        }
    }
}

/// Every built-in Retty action shown in the ⌘ Action Menu, each with an editable keyboard shortcut.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AppAction {
    ActionMenu,
    ShowWaiting,
    ToggleSidebar,
    NewTab,
    NewFloatingPane,
    ToggleFloatPane,
    SplitRight,
    SplitDown,
    ZoomPane,
    FindInTerminal,
    CopyCurrentPath,
    ClearTerminal,
    ClosePane,
    CloseTab,
    NextPane,
    PrevPane,
    FocusPaneUp,
    FocusPaneDown,
    FocusPaneLeft,
    FocusPaneRight,
    NextTab,
    PrevTab,
    SelectTab1,
    SelectTab2,
    SelectTab3,
    SelectTab4,
    SelectTab5,
    SelectTab6,
    SelectTab7,
    SelectTab8,
    SelectTab9,
    NewSession,
    RenameSession,
    RenameTab,
    RenamePane,
    SyncHosts,
    ManageHosts,
    FontIncrease,
    FontDecrease,
    FontReset,
    CheckForUpdates,
    OpenSettings,
}

impl AppAction {
    pub const ALL: &'static [AppAction] = &[
        Self::NewTab,
        Self::NewFloatingPane,
        Self::ToggleFloatPane,
        Self::SplitRight,
        Self::SplitDown,
        Self::ZoomPane,
        Self::FindInTerminal,
        Self::CopyCurrentPath,
        Self::ClearTerminal,
        Self::ClosePane,
        Self::CloseTab,
        Self::NextPane,
        Self::PrevPane,
        Self::FocusPaneUp,
        Self::FocusPaneDown,
        Self::FocusPaneLeft,
        Self::FocusPaneRight,
        Self::NextTab,
        Self::PrevTab,
        Self::SelectTab1,
        Self::SelectTab2,
        Self::SelectTab3,
        Self::SelectTab4,
        Self::SelectTab5,
        Self::SelectTab6,
        Self::SelectTab7,
        Self::SelectTab8,
        Self::SelectTab9,
        Self::NewSession,
        Self::RenameSession,
        Self::RenameTab,
        Self::RenamePane,
        Self::ToggleSidebar,
        Self::ShowWaiting,
        Self::SyncHosts,
        Self::ManageHosts,
        Self::FontIncrease,
        Self::FontDecrease,
        Self::FontReset,
        Self::CheckForUpdates,
        Self::OpenSettings,
        Self::ActionMenu,
    ];

    pub fn id(self) -> &'static str {
        match self {
            Self::ActionMenu => "action_menu",
            Self::ShowWaiting => "show_waiting",
            Self::ToggleSidebar => "toggle_sidebar",
            Self::NewTab => "new_tab",
            Self::NewFloatingPane => "new_floating_pane",
            Self::ToggleFloatPane => "toggle_float_pane",
            Self::SplitRight => "split_right",
            Self::SplitDown => "split_down",
            Self::ZoomPane => "zoom_pane",
            Self::FindInTerminal => "find_in_terminal",
            Self::CopyCurrentPath => "copy_current_path",
            Self::ClearTerminal => "clear_terminal",
            Self::ClosePane => "close_pane",
            Self::CloseTab => "close_tab",
            Self::NextPane => "next_pane",
            Self::PrevPane => "prev_pane",
            Self::FocusPaneUp => "focus_pane_up",
            Self::FocusPaneDown => "focus_pane_down",
            Self::FocusPaneLeft => "focus_pane_left",
            Self::FocusPaneRight => "focus_pane_right",
            Self::NextTab => "next_tab",
            Self::PrevTab => "prev_tab",
            Self::SelectTab1 => "select_tab_1",
            Self::SelectTab2 => "select_tab_2",
            Self::SelectTab3 => "select_tab_3",
            Self::SelectTab4 => "select_tab_4",
            Self::SelectTab5 => "select_tab_5",
            Self::SelectTab6 => "select_tab_6",
            Self::SelectTab7 => "select_tab_7",
            Self::SelectTab8 => "select_tab_8",
            Self::SelectTab9 => "select_tab_9",
            Self::NewSession => "new_session",
            Self::RenameSession => "rename_session",
            Self::RenameTab => "rename_tab",
            Self::RenamePane => "rename_pane",
            Self::SyncHosts => "sync_hosts",
            Self::ManageHosts => "manage_hosts",
            Self::FontIncrease => "font_increase",
            Self::FontDecrease => "font_decrease",
            Self::FontReset => "font_reset",
            Self::CheckForUpdates => "check_for_updates",
            Self::OpenSettings => "open_settings",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::ActionMenu => "Open Action Menu",
            Self::ShowWaiting => "Show Waiting Agents",
            Self::ToggleSidebar => "Toggle Sidebar",
            Self::NewTab => "New Tab",
            Self::NewFloatingPane => "New Floating Pane",
            Self::ToggleFloatPane => "Float / Tile Pane",
            Self::SplitRight => "Split Pane Right",
            Self::SplitDown => "Split Pane Down",
            Self::ZoomPane => "Zoom / Restore Pane",
            Self::FindInTerminal => "Find in Terminal",
            Self::CopyCurrentPath => "Copy Current Path",
            Self::ClearTerminal => "Clear Terminal",
            Self::ClosePane => "Close Pane",
            Self::CloseTab => "Close Tab",
            Self::NextPane => "Next Pane",
            Self::PrevPane => "Previous Pane",
            Self::FocusPaneUp => "Focus Pane Up",
            Self::FocusPaneDown => "Focus Pane Down",
            Self::FocusPaneLeft => "Focus Pane Left",
            Self::FocusPaneRight => "Focus Pane Right",
            Self::NextTab => "Next Tab",
            Self::PrevTab => "Previous Tab",
            Self::SelectTab1 => "Switch to Tab 1",
            Self::SelectTab2 => "Switch to Tab 2",
            Self::SelectTab3 => "Switch to Tab 3",
            Self::SelectTab4 => "Switch to Tab 4",
            Self::SelectTab5 => "Switch to Tab 5",
            Self::SelectTab6 => "Switch to Tab 6",
            Self::SelectTab7 => "Switch to Tab 7",
            Self::SelectTab8 => "Switch to Tab 8",
            Self::SelectTab9 => "Switch to Last Tab",
            Self::NewSession => "New Session",
            Self::RenameSession => "Rename Session",
            Self::RenameTab => "Rename Tab",
            Self::RenamePane => "Rename Pane",
            Self::SyncHosts => "Sync Hosts from Rex",
            Self::ManageHosts => "Manage Hosts",
            Self::FontIncrease => "Increase Font Size",
            Self::FontDecrease => "Decrease Font Size",
            Self::FontReset => "Reset Font Size",
            Self::CheckForUpdates => "Check for Updates",
            Self::OpenSettings => "Open Settings",
        }
    }

    pub fn category(self) -> &'static str {
        match self {
            Self::NewTab
            | Self::NewFloatingPane
            | Self::ToggleFloatPane
            | Self::SplitRight
            | Self::SplitDown
            | Self::ZoomPane
            | Self::FindInTerminal
            | Self::CopyCurrentPath
            | Self::ClearTerminal
            | Self::RenameTab
            | Self::RenamePane
            | Self::ClosePane
            | Self::CloseTab
            | Self::NextPane
            | Self::PrevPane
            | Self::FocusPaneUp
            | Self::FocusPaneDown
            | Self::FocusPaneLeft
            | Self::FocusPaneRight
            | Self::NextTab
            | Self::PrevTab
            | Self::SelectTab1
            | Self::SelectTab2
            | Self::SelectTab3
            | Self::SelectTab4
            | Self::SelectTab5
            | Self::SelectTab6
            | Self::SelectTab7
            | Self::SelectTab8
            | Self::SelectTab9 => "Tabs & Panes",
            Self::NewSession | Self::RenameSession | Self::SyncHosts | Self::ManageHosts => "Sessions & Hosts",
            Self::ToggleSidebar
            | Self::ShowWaiting
            | Self::FontIncrease
            | Self::FontDecrease
            | Self::FontReset
            | Self::CheckForUpdates
            | Self::OpenSettings
            | Self::ActionMenu => "View & App",
        }
    }

    /// Return the 0-based tab slot (`0..=8`) if this action is `SelectTab1..=SelectTab9`.
    pub fn select_tab_index(self) -> Option<usize> {
        match self {
            Self::SelectTab1 => Some(0),
            Self::SelectTab2 => Some(1),
            Self::SelectTab3 => Some(2),
            Self::SelectTab4 => Some(3),
            Self::SelectTab5 => Some(4),
            Self::SelectTab6 => Some(5),
            Self::SelectTab7 => Some(6),
            Self::SelectTab8 => Some(7),
            Self::SelectTab9 => Some(8),
            _ => None,
        }
    }

    #[allow(dead_code)]
    pub fn macos_default_shortcuts(self) -> &'static [&'static str] {
        match self {
            Self::ActionMenu => &["cmd+shift+p"],
            Self::ShowWaiting => &["cmd+shift+a"],
            Self::ToggleSidebar => &["cmd+b"],
            Self::NewTab => &["cmd+t"],
            Self::NewFloatingPane => &["cmd+shift+f"],
            Self::ToggleFloatPane => &["cmd+alt+f"],
            Self::SplitRight => &["cmd+d"],
            Self::SplitDown => &["cmd+shift+d"],
            Self::ZoomPane => &["cmd+shift+z"],
            Self::FindInTerminal => &["cmd+f", "ctrl+shift+f"],
            Self::CopyCurrentPath => &["cmd+shift+c"],
            Self::ClearTerminal => &["cmd+k"],
            Self::ClosePane => &["cmd+w"],
            Self::CloseTab => &["cmd+shift+w"],
            Self::NextPane => &["cmd+]"],
            Self::PrevPane => &["cmd+["],
            Self::FocusPaneUp => &[],
            Self::FocusPaneDown => &[],
            Self::FocusPaneLeft => &[],
            Self::FocusPaneRight => &[],
            Self::NextTab => &["cmd+shift+]"],
            Self::PrevTab => &["cmd+shift+["],
            Self::SelectTab1 => &["cmd+1"],
            Self::SelectTab2 => &["cmd+2"],
            Self::SelectTab3 => &["cmd+3"],
            Self::SelectTab4 => &["cmd+4"],
            Self::SelectTab5 => &["cmd+5"],
            Self::SelectTab6 => &["cmd+6"],
            Self::SelectTab7 => &["cmd+7"],
            Self::SelectTab8 => &["cmd+8"],
            Self::SelectTab9 => &["cmd+9"],
            Self::NewSession => &["cmd+n"],
            Self::RenameSession => &[],
            Self::RenameTab => &[],
            Self::RenamePane => &[],
            Self::SyncHosts => &[],
            Self::ManageHosts => &["cmd+shift+h"],
            Self::FontIncrease => &["cmd+="],
            Self::FontDecrease => &["cmd+-"],
            Self::FontReset => &["cmd+0"],
            Self::CheckForUpdates => &[],
            Self::OpenSettings => &["cmd+,"],
        }
    }

    #[allow(dead_code)]
    pub fn windows_default_shortcuts(self, preset: WindowsShortcutPreset) -> &'static [&'static str] {
        match preset {
            WindowsShortcutPreset::Rex => match self {
                Self::ActionMenu => &["ctrl+shift+p"],
                Self::ShowWaiting => &["ctrl+shift+a"],
                Self::ToggleSidebar => &["ctrl+shift+b"],
                Self::NewTab => &["ctrl+shift+t"],
                Self::NewFloatingPane => &["ctrl+alt+n"],
                Self::ToggleFloatPane => &["ctrl+alt+f"],
                Self::SplitRight => &["ctrl+shift+d"],
                Self::SplitDown => &["ctrl+alt+d"],
                Self::ZoomPane => &["ctrl+shift+z"],
                Self::FindInTerminal => &["ctrl+shift+f", "alt+f"],
                Self::CopyCurrentPath => &["ctrl+alt+c"],
                Self::ClearTerminal => &["ctrl+shift+k"],
                Self::ClosePane => &["ctrl+shift+w"],
                Self::CloseTab => &["ctrl+alt+w"],
                Self::NextPane => &["ctrl+alt+]"],
                Self::PrevPane => &["ctrl+alt+["],
                Self::FocusPaneUp => &[],
                Self::FocusPaneDown => &[],
                Self::FocusPaneLeft => &[],
                Self::FocusPaneRight => &[],
                Self::NextTab => &["ctrl+tab"],
                Self::PrevTab => &["ctrl+shift+tab"],
                Self::SelectTab1 => &["ctrl+1"],
                Self::SelectTab2 => &["ctrl+2"],
                Self::SelectTab3 => &["ctrl+3"],
                Self::SelectTab4 => &["ctrl+4"],
                Self::SelectTab5 => &["ctrl+5"],
                Self::SelectTab6 => &["ctrl+6"],
                Self::SelectTab7 => &["ctrl+7"],
                Self::SelectTab8 => &["ctrl+8"],
                Self::SelectTab9 => &["ctrl+9"],
                Self::NewSession => &["ctrl+shift+n"],
                Self::RenameSession => &[],
                Self::RenameTab => &[],
                Self::RenamePane => &[],
                Self::SyncHosts => &[],
                Self::ManageHosts => &["ctrl+shift+h"],
                Self::FontIncrease => &["ctrl+="],
                Self::FontDecrease => &["ctrl+-"],
                Self::FontReset => &["ctrl+0"],
                Self::CheckForUpdates => &[],
                Self::OpenSettings => &["ctrl+,"],
            },
            WindowsShortcutPreset::Alt => match self {
                Self::ActionMenu => &["alt+shift+p"],
                Self::ShowWaiting => &["alt+shift+a"],
                Self::ToggleSidebar => &["alt+b"],
                Self::NewTab => &["alt+t"],
                Self::NewFloatingPane => &["alt+shift+f"],
                Self::ToggleFloatPane => &["ctrl+alt+f"],
                Self::SplitRight => &["alt+d"],
                Self::SplitDown => &["alt+shift+d"],
                Self::ZoomPane => &["alt+shift+z"],
                Self::FindInTerminal => &["alt+f", "ctrl+shift+f"],
                Self::CopyCurrentPath => &["alt+shift+c"],
                Self::ClearTerminal => &["alt+k"],
                Self::ClosePane => &["alt+w"],
                Self::CloseTab => &["alt+shift+w"],
                Self::NextPane => &["alt+]"],
                Self::PrevPane => &["alt+["],
                Self::FocusPaneUp => &[],
                Self::FocusPaneDown => &[],
                Self::FocusPaneLeft => &[],
                Self::FocusPaneRight => &[],
                Self::NextTab => &["alt+shift+]"],
                Self::PrevTab => &["alt+shift+["],
                Self::SelectTab1 => &["alt+1"],
                Self::SelectTab2 => &["alt+2"],
                Self::SelectTab3 => &["alt+3"],
                Self::SelectTab4 => &["alt+4"],
                Self::SelectTab5 => &["alt+5"],
                Self::SelectTab6 => &["alt+6"],
                Self::SelectTab7 => &["alt+7"],
                Self::SelectTab8 => &["alt+8"],
                Self::SelectTab9 => &["alt+9"],
                Self::NewSession => &["alt+n"],
                Self::RenameSession => &[],
                Self::RenameTab => &[],
                Self::RenamePane => &[],
                Self::SyncHosts => &[],
                Self::ManageHosts => &["alt+shift+h"],
                Self::FontIncrease => &["alt+="],
                Self::FontDecrease => &["alt+-"],
                Self::FontReset => &["alt+0"],
                Self::CheckForUpdates => &[],
                Self::OpenSettings => &["alt+,"],
            },
        }
    }

    pub fn default_shortcuts_for(self, win_preset: WindowsShortcutPreset) -> &'static [&'static str] {
        #[cfg(target_os = "macos")]
        {
            let _ = win_preset;
            self.macos_default_shortcuts()
        }
        #[cfg(not(target_os = "macos"))]
        {
            self.windows_default_shortcuts(win_preset)
        }
    }

    #[allow(dead_code)]
    pub fn default_shortcuts(self) -> &'static [&'static str] {
        self.default_shortcuts_for(WindowsShortcutPreset::default())
    }

    #[allow(dead_code)]
    pub fn default_shortcut(self) -> &'static str {
        self.default_shortcuts().first().copied().unwrap_or("")
    }
}

/// Canonical keyboard shortcut representation (e.g. `cmd+shift+d`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shortcut {
    pub platform: bool,
    pub control: bool,
    pub alt: bool,
    pub shift: bool,
    pub key: String,
}

impl Shortcut {
    pub fn parse(spec: &str) -> Option<Self> {
        let trimmed = spec.trim();
        if trimmed.is_empty() {
            return None;
        }
        let mut s = Self {
            platform: false,
            control: false,
            alt: false,
            shift: false,
            key: String::new(),
        };
        for part in trimmed.split('+') {
            let p = part.trim().to_ascii_lowercase();
            match p.as_str() {
                "cmd" | "super" | "meta" | "platform" => s.platform = true,
                "ctrl" | "control" => s.control = true,
                "alt" | "opt" | "option" => s.alt = true,
                "shift" => s.shift = true,
                "" => {
                    // Handle `cmd++` where the key itself is `+`
                    if s.key.is_empty() {
                        s.key = "+".into();
                    }
                }
                other => s.key = other.to_string(),
            }
        }
        if s.key.is_empty() {
            None
        } else {
            Some(s)
        }
    }

    pub fn to_spec(&self) -> String {
        let mut parts: Vec<&str> = Vec::new();
        if self.platform {
            parts.push("cmd");
        }
        if self.control {
            parts.push("ctrl");
        }
        if self.alt {
            parts.push("alt");
        }
        if self.shift {
            parts.push("shift");
        }
        parts.push(&self.key);
        parts.join("+")
    }

    /// Format into individual keycap labels for display in the Action Menu (e.g. `["⌘", "⇧", "D"]`).
    pub fn display_caps(&self) -> Vec<String> {
        let mut caps = Vec::new();
        if cfg!(target_os = "macos") {
            if self.control {
                caps.push("⌃".into());
            }
            if self.alt {
                caps.push("⌥".into());
            }
            if self.shift {
                caps.push("⇧".into());
            }
            if self.platform {
                caps.push("⌘".into());
            }
        } else {
            if self.control {
                caps.push("Ctrl".into());
            }
            if self.alt {
                caps.push("Alt".into());
            }
            if self.shift {
                caps.push("Shift".into());
            }
            if self.platform {
                caps.push("Win".into());
            }
        }
        let key_cap = match self.key.as_str() {
            "enter" | "return" => "↵".into(),
            "tab" => "⇥".into(),
            "escape" => "Esc".into(),
            "backspace" => "⌫".into(),
            "space" => "Space".into(),
            "up" => "↑".into(),
            "down" => "↓".into(),
            "left" => "←".into(),
            "right" => "→".into(),
            other => other.to_ascii_uppercase(),
        };
        caps.push(key_cap);
        caps
    }

    #[cfg(feature = "gpui")]
    pub fn matches_keystroke(&self, ks: &gpui::Keystroke) -> bool {
        let raw_k = ks.key.to_ascii_lowercase();
        // On macOS, GPUI collapses Shift+symbol keystrokes into the shifted symbol with
        // `modifiers.shift = false` (e.g. `Cmd+Shift+[` arrives as `platform: true, shift: false, key: "{"`).
        let (eff_key, eff_shift) = match unshifted_symbol(&raw_k) {
            Some(base) => (base, true),
            None => (raw_k.as_str(), ks.modifiers.shift),
        };
        let (self_key, self_shift) = match unshifted_symbol(&self.key) {
            Some(base) => (base, true),
            None => (self.key.as_str(), self.shift),
        };
        let key_and_shift_match = (self_key == eff_key && self_shift == eff_shift)
            // Allow both `Cmd+=` and `Cmd+Shift+=` (`Cmd++`) to match `cmd+=` (FontIncrease).
            || (self.key == "=" && !self.shift && eff_key == "=" && eff_shift);
        key_and_shift_match
            && self.platform == ks.modifiers.platform
            && self.control == ks.modifiers.control
            && self.alt == ks.modifiers.alt
    }

    /// Build a recordable shortcut from a GPUI keystroke (requires at least one modifier or F-key).
    #[cfg(feature = "gpui")]
    pub fn from_keystroke(ks: &gpui::Keystroke) -> Option<Self> {
        let raw_key = ks.key.to_ascii_lowercase();
        if matches!(
            raw_key.as_str(),
            "" | "shift" | "control" | "ctrl" | "alt" | "option" | "platform" | "super" | "cmd" | "meta"
        ) {
            return None;
        }
        let is_fn_key = raw_key.starts_with('f') && raw_key[1..].parse::<u8>().is_ok();
        let has_mod = ks.modifiers.platform || ks.modifiers.control || ks.modifiers.alt;
        if !has_mod && !is_fn_key {
            return None;
        }
        let (key, shift) = match unshifted_symbol(&raw_key) {
            Some(base) => (base.to_string(), true),
            None => (raw_key, ks.modifiers.shift),
        };
        Some(Self {
            platform: ks.modifiers.platform,
            control: ks.modifiers.control,
            alt: ks.modifiers.alt,
            shift,
            key,
        })
    }
}

/// Map a shifted US-QWERTY symbol produced by GPUI on macOS back to its base key.
#[cfg(feature = "gpui")]
fn unshifted_symbol(key: &str) -> Option<&'static str> {
    match key {
        "{" => Some("["),
        "}" => Some("]"),
        "+" => Some("="),
        "_" => Some("-"),
        "|" => Some("\\"),
        ":" => Some(";"),
        "\"" => Some("'"),
        "<" => Some(","),
        ">" => Some("."),
        "?" => Some("/"),
        "~" => Some("`"),
        "!" => Some("1"),
        "@" => Some("2"),
        "#" => Some("3"),
        "$" => Some("4"),
        "%" => Some("5"),
        "^" => Some("6"),
        "&" => Some("7"),
        "*" => Some("8"),
        "(" => Some("9"),
        ")" => Some("0"),
        _ => None,
    }
}

impl AppConfig {
    /// Return ALL bound shortcuts for `action` (supports multiple shortcuts per action;
    /// returns empty `Vec` when explicitly unbound).
    pub fn shortcuts_for(&self, action: AppAction) -> Vec<Shortcut> {
        if let Some(specs) = self.keybindings.get(action.id()) {
            specs.iter().filter_map(|s| Shortcut::parse(s)).collect()
        } else {
            action
                .default_shortcuts_for(self.windows_shortcut_preset)
                .iter()
                .filter_map(|s| Shortcut::parse(s))
                .collect()
        }
    }

    /// Return the primary (first) shortcut for `action`, used for compact hover tooltips.
    pub fn shortcut_for(&self, action: AppAction) -> Option<Shortcut> {
        self.shortcuts_for(action).into_iter().next()
    }

    /// Find all OTHER actions currently bound to `sc`.
    pub fn find_conflicts(&self, action: AppAction, sc: &Shortcut) -> Vec<AppAction> {
        AppAction::ALL
            .iter()
            .copied()
            .filter(|&other| other != action && self.shortcuts_for(other).iter().any(|s| s == sc))
            .collect()
    }

    fn remove_shortcut_value(&mut self, action: AppAction, sc: &Shortcut) {
        let mut current = self.shortcuts_for(action);
        let before_len = current.len();
        current.retain(|s| s != sc);
        if current.len() != before_len {
            let specs: Vec<String> = current.iter().map(Shortcut::to_spec).collect();
            self.keybindings.insert(action.id().to_string(), specs);
        }
    }

    /// Add a shortcut to `action` (or replace the shortcut at `replace_idx`), optionally removing
    /// conflicting bindings from other actions.
    pub fn assign_shortcut(
        &mut self,
        action: AppAction,
        replace_idx: Option<usize>,
        sc: Shortcut,
        remove_conflicts: bool,
    ) {
        if remove_conflicts {
            for other in self.find_conflicts(action, &sc) {
                self.remove_shortcut_value(other, &sc);
            }
        }
        let mut current = self.shortcuts_for(action);
        if let Some(idx) = replace_idx {
            if idx < current.len() {
                current[idx] = sc;
            } else {
                current.push(sc);
            }
        } else if !current.contains(&sc) {
            current.push(sc);
        }
        // Deduplicate while preserving order
        let mut dedup: Vec<Shortcut> = Vec::with_capacity(current.len());
        for item in current {
            if !dedup.contains(&item) {
                dedup.push(item);
            }
        }
        let specs: Vec<String> = dedup.iter().map(Shortcut::to_spec).collect();
        self.keybindings.insert(action.id().to_string(), specs);
    }

    /// Remove a single shortcut at `idx` from `action`.
    pub fn remove_shortcut_at(&mut self, action: AppAction, idx: usize) {
        let mut current = self.shortcuts_for(action);
        if idx < current.len() {
            current.remove(idx);
            let specs: Vec<String> = current.iter().map(Shortcut::to_spec).collect();
            self.keybindings.insert(action.id().to_string(), specs);
        }
    }

    /// Explicitly clear (unbind) all shortcuts for `action`.
    #[allow(dead_code)]
    pub fn clear_shortcuts(&mut self, action: AppAction) {
        self.keybindings.insert(action.id().to_string(), Vec::new());
    }

    #[cfg(feature = "gpui")]
    pub fn match_action(&self, ks: &gpui::Keystroke) -> Option<AppAction> {
        AppAction::ALL.iter().copied().find(|&action| {
            self.shortcuts_for(action)
                .iter()
                .any(|sc| sc.matches_keystroke(ks))
        })
    }
}

impl AppConfig {
    /// Remove duplicate hosts that share the same protocol (`backend`) and normalized address,
    /// keeping the first occurrence. Returns `true` if any duplicates were removed.
    pub fn deduplicate_hosts(&mut self) -> bool {
        let before = self.hosts.len();
        let mut seen = std::collections::HashSet::new();
        self.hosts.retain(|h| h.allow_duplicate || seen.insert(h.dedupe_key()));
        self.hosts.len() != before
    }

    pub fn config_path() -> PathBuf {
        let base = dirs::config_dir().unwrap_or_else(|| PathBuf::from("."));
        base.join("retty").join("config.json")
    }

    pub fn load() -> Self {
        let path = Self::config_path();
        if let Ok(text) = fs::read_to_string(&path) {
            if let Ok(mut cfg) = serde_json::from_str::<Self>(&text) {
                let deduped = cfg.deduplicate_hosts();
                if cfg.hosts.is_empty() {
                    cfg.hosts.push(HostConfig::local_default());
                }
                if deduped {
                    let _ = cfg.save();
                }
                if cfg.font_family.trim().is_empty()
                    || cfg.font_family.eq_ignore_ascii_case("monospace")
                {
                    cfg.font_family = default_font_family();
                }
                // Migrate legacy single `theme` field into separate light_theme / dark_theme
                if let Some(legacy) = cfg.theme.take() {
                    let th = crate::theme::Theme::by_name(&legacy);
                    if th.dark {
                        cfg.dark_theme = th.id.to_string();
                    } else {
                        cfg.light_theme = th.id.to_string();
                    }
                    // Preserve user's explicit light/dark pick if `appearance` wasn't in old file
                    if !text.contains("\"appearance\"") {
                        cfg.appearance = if th.dark { "dark" } else { "light" }.to_string();
                    }
                }
                cfg.window_opacity = clamp_window_opacity(cfg.window_opacity);
                cfg.window_blur = clamp_window_blur(cfg.window_blur);
                return cfg;
            }
        }
        let cfg = Self::default();
        let _ = cfg.save();
        cfg
    }

    /// If a local `herdr-core` daemon is running and the user hasn't explicitly removed it,
    /// ensure a local `herdr-core` host is listed right below `This Mac` (`This PC` / `Local`).
    /// Returns `true` if `self.hosts` was modified.
    pub fn ensure_local_herdr_core_if_running(&mut self, herdr_running: bool) -> bool {
        if !herdr_running
            || self.dismissed_local_herdr_core
            || self.hosts.iter().any(HostConfig::is_local_herdr_core)
        {
            return false;
        }
        let insert_idx = self
            .hosts
            .iter()
            .position(HostConfig::is_local_rex)
            .map(|i| i + 1)
            .unwrap_or(0);
        self.hosts.insert(insert_idx, HostConfig::local_herdr_core());
        true
    }

    /// Load config and auto-discover a running local `herdr-core` daemon on startup (persisting
    /// it once unless the user has explicitly removed it from Hosts).
    pub fn load_with_local_discovery() -> Self {
        let mut cfg = Self::load();
        if cfg.ensure_local_herdr_core_if_running(crate::herdr::client::local_herdr_running()) {
            let _ = cfg.save();
        }
        cfg
    }

    pub fn save(&self) -> anyhow::Result<()> {
        let path = Self::config_path();
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_string_pretty(self)?;
        fs::write(&path, json)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o600));
        }
        Ok(())
    }
}

/// Split an optional `?jump=...` suffix off a raw URL (e.g. `ssh://user@target?jump=bastion`).
pub fn split_inline_jump(input: &str) -> (String, Option<String>) {
    let trimmed = input.trim();
    if let Some((base, query)) = trimmed.split_once('?') {
        for pair in query.split('&') {
            if let Some(val) = pair.strip_prefix("jump=") {
                if !val.trim().is_empty() {
                    return (base.trim_end_matches('/').to_string(), Some(val.trim().to_string()));
                }
            }
        }
    }
    (trimmed.to_string(), None)
}

/// Normalize a list of structured `(host, password)` jump hop inputs into validated `JumpHopConfig`s.
/// Supports comma-separated entries inside a single row (inheriting that row's optional password only
/// when a single hop is given, or assigning the row password to each split hop if non-empty).
pub fn normalize_jump_hops(rows: &[(String, String)]) -> Result<Vec<JumpHopConfig>, String> {
    let mut out = Vec::new();
    for (raw_host, raw_pw) in rows {
        let trimmed = raw_host.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Some(norm) = normalize_jump_host(trimmed)? else {
            continue;
        };
        let pw = if raw_pw.is_empty() {
            None
        } else {
            Some(raw_pw.clone())
        };
        for hop in norm.split(',') {
            if !hop.is_empty() {
                out.push(JumpHopConfig {
                    host: hop.to_string(),
                    password: pw.clone(),
                });
            }
        }
    }
    Ok(out)
}

/// Validate and normalize an OpenSSH ProxyJump (`-J`) specification (`bastion`, `user@bastion:2222`, or `hop1,hop2`).
pub fn normalize_jump_host(input: &str) -> Result<Option<String>, String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let mut hops = Vec::new();
    for raw_hop in trimmed.split(',') {
        let mut h = raw_hop.trim();
        if let Some(rest) = h.strip_prefix("ssh://").or_else(|| h.strip_prefix("SSH://")) {
            h = rest;
        }
        h = h.trim_end_matches('/');
        if h.is_empty() {
            continue;
        }
        if h.starts_with('-')
            || h.starts_with('@')
            || h.ends_with('@')
            || h.contains('/')
            || h.chars().any(|c| c.is_whitespace() || c.is_control())
        {
            return Err(format!(
                "Invalid SSH jump host: {h} (use user@bastion[:port] or ~/.ssh/config alias)"
            ));
        }
        hops.push(h.to_string());
    }
    if hops.is_empty() {
        Ok(None)
    } else {
        Ok(Some(hops.join(",")))
    }
}

/// Embed `?jump=...` on an `ssh://` URL for passing down to SSH transports.
pub fn ssh_url_with_jump(url: &str, jump_host: Option<&str>) -> String {
    if url.to_ascii_lowercase().starts_with("ssh://") {
        if let Some(j) = jump_host.map(str::trim).filter(|s| !s.is_empty()) {
            let (base, _) = split_inline_jump(url);
            return format!("{base}?jump={j}");
        }
    }
    url.to_string()
}

/// Split the portion after `ssh://` into `(authority, Option<jump_host>)`.
pub fn split_ssh_authority_and_jump(after_scheme: &str) -> (&str, Option<&str>) {
    if let Some((auth, query)) = after_scheme.split_once('?') {
        for pair in query.split('&') {
            if let Some(val) = pair.strip_prefix("jump=") {
                let v = val.trim();
                if !v.is_empty() {
                    return (auth.trim_end_matches('/'), Some(v));
                }
            }
        }
        return (auth.trim_end_matches('/'), None);
    }
    (after_scheme.trim_end_matches('/'), None)
}

/// Chain an existing jump host with an additional SSH hop (deduplicating adjacent identical hops).
pub fn chain_jump_hosts(base_jump: Option<&str>, extra_hop: Option<&str>) -> Option<String> {
    let mut hops: Vec<String> = Vec::new();
    for part in [base_jump, extra_hop].into_iter().flatten() {
        if let Ok(Some(norm)) = normalize_jump_host(part) {
            for h in norm.split(',') {
                if hops.last().map(String::as_str) != Some(h) {
                    hops.push(h.to_string());
                }
            }
        }
    }
    if hops.is_empty() {
        None
    } else {
        Some(hops.join(","))
    }
}

/// Normalize a host address for a specific backend (`Rex` or `HerdrCore`).
/// For `HerdrCore`, bare hostnames / `user@host` / SSH aliases default to `ssh://...`
/// (while `local://` and `unix://` are accepted directly).
pub fn normalize_host_url_for_backend(input: &str, backend: HostBackend) -> Result<String, String> {
    let (base_input, _) = split_inline_jump(input);
    let trimmed = base_input.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return Err("Enter a host address".into());
    }
    if backend == HostBackend::HerdrCore {
        if trimmed.eq_ignore_ascii_case("local") || trimmed.eq_ignore_ascii_case("local://") {
            return Ok("local://".into());
        }
        if trimmed.to_ascii_lowercase().starts_with("unix://") {
            return Ok(trimmed.to_string());
        }
        let rest = if trimmed.to_ascii_lowercase().starts_with("ssh://") {
            &trimmed[6..]
        } else if trimmed.contains("://") {
            return Err("herdr-core supports ssh://user@host, ~/.ssh/config alias, local://, or unix://".into());
        } else {
            trimmed
        };
        if rest.is_empty()
            || rest.starts_with('-')
            || rest.chars().any(|c| c.is_whitespace() || c.is_control())
        {
            return Err("Invalid ssh:// address (use ssh://user@host or ~/.ssh/config alias)".into());
        }
        if rest.starts_with('@') || rest.ends_with('@') || rest.contains('/') {
            return Err("Invalid ssh:// address (use ssh://user@host[:port])".into());
        }
        return Ok(format!("ssh://{rest}"));
    }
    normalize_host_url(trimmed)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortcuts_parse_rebind_and_resolve_conflicts() {
        let mut cfg = AppConfig::default();
        assert_eq!(
            cfg.shortcut_for(AppAction::NewTab),
            Shortcut::parse(AppAction::NewTab.default_shortcut())
        );

        // Multiple shortcuts per action!
        let sc1 = Shortcut::parse("cmd+shift+k").unwrap();
        let sc2 = Shortcut::parse("alt+t").unwrap();
        assert_eq!(sc1.to_spec(), "cmd+shift+k");
        cfg.assign_shortcut(AppAction::NewTab, Some(0), sc1.clone(), true);
        cfg.assign_shortcut(AppAction::NewTab, None, sc2.clone(), true);
        assert_eq!(cfg.shortcuts_for(AppAction::NewTab), vec![sc1.clone(), sc2.clone()]);

        // Conflict detection finds NewTab when binding sc1 to SplitRight
        assert_eq!(cfg.find_conflicts(AppAction::SplitRight, &sc1), vec![AppAction::NewTab]);
        // Removing conflict removes ONLY sc1 from NewTab, keeping sc2 intact!
        cfg.assign_shortcut(AppAction::SplitRight, Some(0), sc1.clone(), true);
        assert_eq!(cfg.shortcuts_for(AppAction::SplitRight), vec![sc1]);
        assert_eq!(cfg.shortcuts_for(AppAction::NewTab), vec![sc2]);

        // Removing the remaining shortcut leaves an action unbound
        cfg.remove_shortcut_at(AppAction::NewTab, 0);
        assert!(cfg.shortcuts_for(AppAction::NewTab).is_empty());

        // Legacy single-string JSON keybindings deserialize cleanly
        let legacy_json = r#"{"keybindings":{"new_tab":"cmd+k","close_pane":""}}"#;
        let parsed: AppConfig = serde_json::from_str(legacy_json).unwrap();
        assert_eq!(parsed.shortcuts_for(AppAction::NewTab), vec![Shortcut::parse("cmd+k").unwrap()]);
        assert!(parsed.shortcuts_for(AppAction::ClosePane).is_empty());

        // Last active selection & copy_on_select round-trip cleanly through config JSON
        let mut with_last = AppConfig::default();
        assert!(with_last.copy_on_select);
        with_last.copy_on_select = false;
        with_last.last_host_id = Some("local".into());
        with_last.last_session_id = Some("sess-1".into());
        with_last.last_window_id = Some("win-2".into());
        with_last.last_block_id = Some("blk-3".into());
        let json = serde_json::to_string(&with_last).unwrap();
        let restored: AppConfig = serde_json::from_str(&json).unwrap();
        assert!(!restored.copy_on_select);
        assert_eq!(restored.last_host_id.as_deref(), Some("local"));
        assert_eq!(restored.last_session_id.as_deref(), Some("sess-1"));
        assert_eq!(restored.last_window_id.as_deref(), Some("win-2"));
        assert_eq!(restored.last_block_id.as_deref(), Some("blk-3"));
    }

    #[test]
    fn ssh_jump_normalization_chaining_and_separate_light_dark_themes() {
        assert_eq!(
            normalize_jump_host("ssh://ops@bastion:2222, jump2").unwrap().as_deref(),
            Some("ops@bastion:2222,jump2")
        );
        assert!(normalize_jump_host("-oProxyCommand=bad").is_err());
        assert_eq!(
            chain_jump_hosts(Some("edge"), Some("bastion,bastion")).as_deref(),
            Some("edge,bastion")
        );

        let cfg = HostConfig::new_full(
            "GPU",
            "ssh://ml@10.0.1.5?jump=ops@bastion",
            HostBackend::HerdrCore,
            None,
        );
        assert_eq!(cfg.url, "ssh://ml@10.0.1.5");
        assert_eq!(cfg.jump_host.as_deref(), Some("ops@bastion"));
        assert_eq!(cfg.transport_url(), "ssh://ml@10.0.1.5?jump=ops@bastion");

        // Separate light & dark themes resolve cleanly across appearance modes
        let t_light = crate::theme::Theme::resolve("auto", "github-light", "tokyo-night", false);
        let t_dark = crate::theme::Theme::resolve("auto", "github-light", "tokyo-night", true);
        assert_eq!(t_light.id, "github-light");
        assert!(!t_light.dark);
        assert_eq!(t_dark.id, "tokyo-night");
        assert!(t_dark.dark);
        assert_eq!(
            crate::theme::Theme::resolve("light", "catppuccin-latte", "gruvbox-dark", true).id,
            "catppuccin-latte"
        );
    }

    #[cfg(feature = "gpui")]
    #[test]
    fn matches_macos_shifted_brackets_and_action_menu_shortcuts() {
        let cfg = AppConfig::default();

        // GPUI on macOS sends `Cmd+Shift+[` as `platform: true, shift: false, key: "{"`
        let ks_prev_macos = gpui::Keystroke {
            modifiers: gpui::Modifiers {
                platform: true,
                shift: false,
                ..Default::default()
            },
            key: "{".into(),
            key_char: None,
        };
        let ks_next_macos = gpui::Keystroke {
            modifiers: gpui::Modifiers {
                platform: true,
                shift: false,
                ..Default::default()
            },
            key: "}".into(),
            key_char: None,
        };
        let sc_prev = Shortcut::parse("cmd+shift+[").unwrap();
        let sc_next = Shortcut::parse("cmd+shift+]").unwrap();
        assert!(sc_prev.matches_keystroke(&ks_prev_macos));
        assert!(sc_next.matches_keystroke(&ks_next_macos));
        assert_eq!(Shortcut::from_keystroke(&ks_prev_macos), Some(sc_prev.clone()));
        assert_eq!(Shortcut::from_keystroke(&ks_next_macos), Some(sc_next.clone()));

        #[cfg(target_os = "macos")]
        {
            assert_eq!(cfg.match_action(&ks_prev_macos), Some(AppAction::PrevTab));
            assert_eq!(cfg.match_action(&ks_next_macos), Some(AppAction::NextTab));

            let ks_cmd_shift_p = gpui::Keystroke {
                modifiers: gpui::Modifiers {
                    platform: true,
                    shift: true,
                    ..Default::default()
                },
                key: "p".into(),
                key_char: None,
            };
            let ks_cmd_k = gpui::Keystroke {
                modifiers: gpui::Modifiers {
                    platform: true,
                    ..Default::default()
                },
                key: "k".into(),
                key_char: None,
            };
            assert_eq!(cfg.match_action(&ks_cmd_shift_p), Some(AppAction::ActionMenu));
            assert_eq!(cfg.match_action(&ks_cmd_k), Some(AppAction::ClearTerminal));

            for (digit, expected) in [
                ("1", AppAction::SelectTab1),
                ("2", AppAction::SelectTab2),
                ("5", AppAction::SelectTab5),
                ("9", AppAction::SelectTab9),
            ] {
                let ks_num = gpui::Keystroke {
                    modifiers: gpui::Modifiers {
                        platform: true,
                        ..Default::default()
                    },
                    key: digit.into(),
                    key_char: None,
                };
                assert_eq!(cfg.match_action(&ks_num), Some(expected));
            }
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = cfg;
        }

        // Verify both Windows shortcut presets (Rex default vs Mac-like Alt) across all OS builds
        assert_eq!(
            AppAction::NewTab.windows_default_shortcuts(WindowsShortcutPreset::Rex),
            &["ctrl+shift+t"]
        );
        assert_eq!(
            AppAction::ClosePane.windows_default_shortcuts(WindowsShortcutPreset::Rex),
            &["ctrl+shift+w"]
        );
        assert_eq!(
            AppAction::SelectTab1.windows_default_shortcuts(WindowsShortcutPreset::Rex),
            &["ctrl+1"]
        );
        assert_eq!(
            AppAction::SelectTab9.windows_default_shortcuts(WindowsShortcutPreset::Rex),
            &["ctrl+9"]
        );

        assert_eq!(
            AppAction::NewTab.windows_default_shortcuts(WindowsShortcutPreset::Alt),
            &["alt+t"]
        );
        assert_eq!(
            AppAction::ClosePane.windows_default_shortcuts(WindowsShortcutPreset::Alt),
            &["alt+w"]
        );
        assert_eq!(
            AppAction::CloseTab.windows_default_shortcuts(WindowsShortcutPreset::Alt),
            &["alt+shift+w"]
        );
        assert_eq!(
            AppAction::SelectTab1.windows_default_shortcuts(WindowsShortcutPreset::Alt),
            &["alt+1"]
        );
        assert_eq!(
            AppAction::SelectTab9.windows_default_shortcuts(WindowsShortcutPreset::Alt),
            &["alt+9"]
        );
        assert_eq!(
            AppAction::NextTab.windows_default_shortcuts(WindowsShortcutPreset::Alt),
            &["alt+shift+]"]
        );
        assert_eq!(
            AppAction::PrevTab.windows_default_shortcuts(WindowsShortcutPreset::Alt),
            &["alt+shift+["]
        );
        assert_eq!(
            AppAction::ClearTerminal.windows_default_shortcuts(WindowsShortcutPreset::Alt),
            &["alt+k"]
        );
        assert_eq!(
            AppAction::FindInTerminal.macos_default_shortcuts(),
            &["cmd+f", "ctrl+shift+f"]
        );
        assert_eq!(
            AppAction::FindInTerminal.windows_default_shortcuts(WindowsShortcutPreset::Rex),
            &["ctrl+shift+f", "alt+f"]
        );
        assert_eq!(
            AppAction::FindInTerminal.windows_default_shortcuts(WindowsShortcutPreset::Alt),
            &["alt+f", "ctrl+shift+f"]
        );
        assert_eq!(
            AppAction::ActionMenu.windows_default_shortcuts(WindowsShortcutPreset::Alt),
            &["alt+shift+p"]
        );
        let ks_alt_t = gpui::Keystroke {
            modifiers: gpui::Modifiers {
                alt: true,
                ..Default::default()
            },
            key: "t".into(),
            key_char: None,
        };
        assert!(Shortcut::parse("alt+t").unwrap().matches_keystroke(&ks_alt_t));
    }

    #[test]
    fn auto_adds_running_local_herdr_core_below_local_rex_unless_dismissed() {
        let mut cfg = AppConfig::default();
        cfg.hosts.push(HostConfig::new("zfu-PC", "http://192.168.23.4:7770"));

        // When herdr-core is not running, hosts remain unchanged
        assert!(!cfg.ensure_local_herdr_core_if_running(false));
        assert_eq!(cfg.hosts.len(), 2);

        // When herdr-core is running, insert right below local Rex ("This Mac")
        assert!(cfg.ensure_local_herdr_core_if_running(true));
        assert_eq!(cfg.hosts.len(), 3);
        assert!(cfg.hosts[0].is_local_rex());
        assert!(cfg.hosts[1].is_local_herdr_core());
        assert_eq!(cfg.hosts[2].label, "zfu-PC");

        // Idempotent when already present
        assert!(!cfg.ensure_local_herdr_core_if_running(true));
        assert_eq!(cfg.hosts.len(), 3);

        // Removing local herdr-core sets dismissed flag, preventing re-add on restart
        cfg.hosts.retain(|h| !h.is_local_herdr_core());
        cfg.dismissed_local_herdr_core = true;
        let json = serde_json::to_string(&cfg).unwrap();
        let mut reloaded: AppConfig = serde_json::from_str(&json).unwrap();
        assert!(reloaded.dismissed_local_herdr_core);
        assert!(!reloaded.ensure_local_herdr_core_if_running(true));
        assert_eq!(reloaded.hosts.len(), 2);
    }

    #[test]
    fn vertical_tabs_defaults_to_false_and_round_trips() {
        let def = AppConfig::default();
        assert!(!def.vertical_tabs);

        // Existing config JSON without `vertical_tabs` deserializes to false (horizontal tabs default)
        let legacy: AppConfig = serde_json::from_str("{}").unwrap();
        assert!(!legacy.vertical_tabs);

        // Persisting vertical_tabs = true round-trips cleanly
        let mut vertical = AppConfig::default();
        vertical.vertical_tabs = true;
        let json = serde_json::to_string(&vertical).unwrap();
        let reloaded: AppConfig = serde_json::from_str(&json).unwrap();
        assert!(reloaded.vertical_tabs);
    }

    #[test]
    fn app_icon_defaults_to_classic_and_round_trips() {
        let def = AppConfig::default();
        assert_eq!(def.app_icon, AppIconStyle::Classic);

        let legacy: AppConfig = serde_json::from_str("{}").unwrap();
        assert_eq!(legacy.app_icon, AppIconStyle::Classic);

        for style in AppIconStyle::ALL {
            let mut cfg = AppConfig::default();
            cfg.app_icon = *style;
            let json = serde_json::to_string(&cfg).unwrap();
            let reloaded: AppConfig = serde_json::from_str(&json).unwrap();
            assert_eq!(reloaded.app_icon, *style);
        }
    }

    #[test]
    fn deduplicate_hosts_merges_exact_dupes_while_preserving_ports_protocols_and_jumps() {
        let mut cfg = AppConfig::default();
        cfg.hosts = vec![
            HostConfig::new("mbp-1", "https://mbp.tail.ts.net"),
            HostConfig::new("mbp-2", "https://mbp.tail.ts.net/"),
            HostConfig::new("mbp-3", "wss://MBP.TAIL.TS.NET"),
            // Same IP, different port-forwarded SSH ports -> distinct machines!
            HostConfig::new("box-a", "ssh://zfu@1.2.3.4:2222"),
            HostConfig::new("box-b", "ssh://zfu@1.2.3.4:2223"),
            HostConfig::new("box-a-dup", "ssh://zfu@1.2.3.4:2222"),
            // Same internal IP via different jump bastions -> distinct machines!
            HostConfig::new_full("int-a", "ssh://zfu@10.0.0.5", HostBackend::Rex, Some("bastion-a".into())),
            HostConfig::new_full("int-b", "ssh://zfu@10.0.0.5", HostBackend::Rex, Some("bastion-b".into())),
            // Same address, different backend protocol (Rex vs herdr-core) -> distinct!
            HostConfig::new_with_backend("hc", "ssh://zfu@1.2.3.4:2222", HostBackend::HerdrCore),
        ];

        assert!(cfg.deduplicate_hosts());
        let labels: Vec<&str> = cfg.hosts.iter().map(|h| h.label.as_str()).collect();
        assert_eq!(labels, vec!["mbp-1", "box-a", "box-b", "int-a", "int-b", "hc"]);
        assert!(!cfg.deduplicate_hosts());
    }

    #[test]
    fn backup_connection_normalizes_dedupes_and_orders_candidates() {
        let mut h = HostConfig::new("MBP", "ssh://zfu@192.168.1.50");
        h.backup_url = Some("https://mbp.tail2d7bb.ts.net/".into());
        assert_eq!(
            h.backup_transport_url().as_deref(),
            Some("https://mbp.tail2d7bb.ts.net")
        );
        assert_eq!(
            h.all_transport_urls(),
            vec![
                ("ssh://zfu@192.168.1.50".to_string(), false),
                ("https://mbp.tail2d7bb.ts.net".to_string(), true),
                ("https://mbp.tail2d7bb.ts.net:7297".to_string(), true),
            ]
        );

        // Backup identical to primary is ignored
        let mut same = HostConfig::new("Same", "ssh://zfu@mini");
        same.backup_url = Some("ssh://zfu@mini".into());
        assert_eq!(same.backup_transport_url(), None);
        assert_eq!(
            same.all_transport_urls(),
            vec![("ssh://zfu@mini".to_string(), false)]
        );

        // JSON round-trip preserves backup_url and handles legacy configs without it
        let json = serde_json::to_string(&h).unwrap();
        let reloaded: HostConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(reloaded.backup_url, h.backup_url);
    }

    #[test]
    fn window_opacity_defaults_clamps_and_roundtrips() {
        assert!((AppConfig::default().window_opacity - WINDOW_OPACITY_DEFAULT).abs() < 1e-6);
        assert!((clamp_window_opacity(0.10) - WINDOW_OPACITY_MIN).abs() < 1e-6);
        assert!((clamp_window_opacity(1.50) - WINDOW_OPACITY_MAX).abs() < 1e-6);
        assert!((clamp_window_opacity(f32::NAN) - WINDOW_OPACITY_DEFAULT).abs() < 1e-6);
        assert!((clamp_window_opacity(0.849) - 0.85).abs() < 1e-6);

        // Legacy config without window_opacity / window_blur falls back to defaults
        let legacy: AppConfig = serde_json::from_str("{}").unwrap();
        assert!((legacy.window_opacity - WINDOW_OPACITY_DEFAULT).abs() < 1e-6);
        assert_eq!(legacy.window_blur, WINDOW_BLUR_DEFAULT);
        assert_eq!(clamp_window_blur(0), 0);
        assert_eq!(clamp_window_blur(120), WINDOW_BLUR_MAX);

        // Explicit values round-trip cleanly
        let mut cfg = AppConfig::default();
        cfg.window_opacity = 1.0;
        cfg.window_blur = 40;
        let json = serde_json::to_string(&cfg).unwrap();
        let reloaded: AppConfig = serde_json::from_str(&json).unwrap();
        assert!((reloaded.window_opacity - 1.0).abs() < 1e-6);
        assert_eq!(reloaded.window_blur, 40);
    }
}
