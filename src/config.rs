use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use uuid::Uuid;

/// Backend daemon protocol for a configured host.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum HostBackend {
    #[default]
    Rex,
    HerdrCore,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostConfig {
    pub id: String,
    pub label: String,
    /// `local://`, `unix:///...`, `https://...`, `http://...`, or `ssh://[user@]host[:port]`
    pub url: String,
    #[serde(default)]
    pub backend: HostBackend,
    /// Optional OpenSSH ProxyJump (`-J`) spec, e.g. `user@bastion` or `hop1,hop2`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jump_host: Option<String>,
    #[serde(default)]
    pub icon: Option<String>,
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
        Self {
            id: Uuid::new_v4().to_string(),
            label,
            url: normalized,
            backend,
            jump_host: resolved_jump,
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
            backend: HostBackend::Rex,
            jump_host: None,
            icon: Some("laptop".to_string()),
        }
    }

    pub fn local_herdr_core() -> Self {
        Self {
            id: "local-herdr-core".to_string(),
            label: if cfg!(target_os = "macos") {
                "This Mac (herdr-core)".to_string()
            } else if cfg!(target_os = "windows") {
                "This PC (herdr-core)".to_string()
            } else {
                "Local (herdr-core)".to_string()
            },
            url: "local://".to_string(),
            backend: HostBackend::HerdrCore,
            jump_host: None,
            icon: Some("laptop".to_string()),
        }
    }

    /// Returns the transport URL, embedding `?jump=...` for `ssh://` endpoints when `jump_host` is set.
    pub fn transport_url(&self) -> String {
        ssh_url_with_jump(&self.url, self.jump_host.as_deref())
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
    /// User-customized shortcuts keyed by `AppAction::id()` (e.g. `"new_tab" -> ["cmd+t", "ctrl+t"]`).
    /// An empty list `[]` explicitly unbinds a default shortcut.
    /// Backward-compatible with legacy single-string values (`"new_tab": "cmd+t"`).
    #[serde(default, deserialize_with = "deserialize_keybindings")]
    pub keybindings: HashMap<String, Vec<String>>,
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

fn default_language() -> String {
    "auto".to_string()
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
            keybindings: HashMap::new(),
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
    SplitRight,
    SplitDown,
    ZoomPane,
    ClosePane,
    CloseTab,
    NextTab,
    PrevTab,
    NewSession,
    SyncHosts,
    ManageHosts,
    FontIncrease,
    FontDecrease,
    FontReset,
    OpenSettings,
}

impl AppAction {
    pub const ALL: &'static [AppAction] = &[
        Self::NewTab,
        Self::SplitRight,
        Self::SplitDown,
        Self::ZoomPane,
        Self::ClosePane,
        Self::CloseTab,
        Self::NextTab,
        Self::PrevTab,
        Self::NewSession,
        Self::ToggleSidebar,
        Self::ShowWaiting,
        Self::SyncHosts,
        Self::ManageHosts,
        Self::FontIncrease,
        Self::FontDecrease,
        Self::FontReset,
        Self::OpenSettings,
        Self::ActionMenu,
    ];

    pub fn id(self) -> &'static str {
        match self {
            Self::ActionMenu => "action_menu",
            Self::ShowWaiting => "show_waiting",
            Self::ToggleSidebar => "toggle_sidebar",
            Self::NewTab => "new_tab",
            Self::SplitRight => "split_right",
            Self::SplitDown => "split_down",
            Self::ZoomPane => "zoom_pane",
            Self::ClosePane => "close_pane",
            Self::CloseTab => "close_tab",
            Self::NextTab => "next_tab",
            Self::PrevTab => "prev_tab",
            Self::NewSession => "new_session",
            Self::SyncHosts => "sync_hosts",
            Self::ManageHosts => "manage_hosts",
            Self::FontIncrease => "font_increase",
            Self::FontDecrease => "font_decrease",
            Self::FontReset => "font_reset",
            Self::OpenSettings => "open_settings",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::ActionMenu => "Open Action Menu",
            Self::ShowWaiting => "Show Waiting Agents",
            Self::ToggleSidebar => "Toggle Sidebar",
            Self::NewTab => "New Tab",
            Self::SplitRight => "Split Pane Right",
            Self::SplitDown => "Split Pane Down",
            Self::ZoomPane => "Zoom / Restore Pane",
            Self::ClosePane => "Close Pane",
            Self::CloseTab => "Close Tab",
            Self::NextTab => "Next Tab",
            Self::PrevTab => "Previous Tab",
            Self::NewSession => "New Session",
            Self::SyncHosts => "Sync Hosts from Rex",
            Self::ManageHosts => "Manage Hosts",
            Self::FontIncrease => "Increase Font Size",
            Self::FontDecrease => "Decrease Font Size",
            Self::FontReset => "Reset Font Size",
            Self::OpenSettings => "Open Settings",
        }
    }

    pub fn category(self) -> &'static str {
        match self {
            Self::NewTab
            | Self::SplitRight
            | Self::SplitDown
            | Self::ZoomPane
            | Self::ClosePane
            | Self::CloseTab
            | Self::NextTab
            | Self::PrevTab => "Tabs & Panes",
            Self::NewSession | Self::SyncHosts | Self::ManageHosts => "Sessions & Hosts",
            Self::ToggleSidebar
            | Self::ShowWaiting
            | Self::FontIncrease
            | Self::FontDecrease
            | Self::FontReset
            | Self::OpenSettings
            | Self::ActionMenu => "View & App",
        }
    }

    pub fn default_shortcut(self) -> &'static str {
        #[cfg(target_os = "macos")]
        {
            match self {
                Self::ActionMenu => "cmd+k",
                Self::ShowWaiting => "cmd+shift+a",
                Self::ToggleSidebar => "cmd+b",
                Self::NewTab => "cmd+t",
                Self::SplitRight => "cmd+d",
                Self::SplitDown => "cmd+shift+d",
                Self::ZoomPane => "cmd+shift+z",
                Self::ClosePane => "cmd+w",
                Self::CloseTab => "cmd+shift+w",
                Self::NextTab => "cmd+shift+]",
                Self::PrevTab => "cmd+shift+[",
                Self::NewSession => "cmd+n",
                Self::SyncHosts => "",
                Self::ManageHosts => "cmd+shift+h",
                Self::FontIncrease => "cmd+=",
                Self::FontDecrease => "cmd+-",
                Self::FontReset => "cmd+0",
                Self::OpenSettings => "cmd+,",
            }
        }
        #[cfg(not(target_os = "macos"))]
        {
            match self {
                Self::ActionMenu => "ctrl+shift+p",
                Self::ShowWaiting => "ctrl+shift+a",
                Self::ToggleSidebar => "ctrl+shift+b",
                Self::NewTab => "ctrl+shift+t",
                Self::SplitRight => "ctrl+shift+d",
                Self::SplitDown => "ctrl+alt+d",
                Self::ZoomPane => "ctrl+shift+z",
                Self::ClosePane => "ctrl+shift+w",
                Self::CloseTab => "ctrl+alt+w",
                Self::NextTab => "ctrl+tab",
                Self::PrevTab => "ctrl+shift+tab",
                Self::NewSession => "ctrl+shift+n",
                Self::SyncHosts => "",
                Self::ManageHosts => "ctrl+shift+h",
                Self::FontIncrease => "ctrl+=",
                Self::FontDecrease => "ctrl+-",
                Self::FontReset => "ctrl+0",
                Self::OpenSettings => "ctrl+,",
            }
        }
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

    pub fn matches_keystroke(&self, ks: &gpui::Keystroke) -> bool {
        let k = ks.key.to_ascii_lowercase();
        let key_match = self.key == k || (self.key == "=" && k == "+");
        key_match
            && self.platform == ks.modifiers.platform
            && self.control == ks.modifiers.control
            && self.alt == ks.modifiers.alt
            && self.shift == ks.modifiers.shift
    }

    /// Build a recordable shortcut from a GPUI keystroke (requires at least one modifier or F-key).
    pub fn from_keystroke(ks: &gpui::Keystroke) -> Option<Self> {
        let key = ks.key.to_ascii_lowercase();
        if matches!(
            key.as_str(),
            "" | "shift" | "control" | "ctrl" | "alt" | "option" | "platform" | "super" | "cmd" | "meta"
        ) {
            return None;
        }
        let is_fn_key = key.starts_with('f') && key[1..].parse::<u8>().is_ok();
        let has_mod = ks.modifiers.platform || ks.modifiers.control || ks.modifiers.alt;
        if !has_mod && !is_fn_key {
            return None;
        }
        Some(Self {
            platform: ks.modifiers.platform,
            control: ks.modifiers.control,
            alt: ks.modifiers.alt,
            shift: ks.modifiers.shift,
            key,
        })
    }
}

impl AppConfig {
    /// Return ALL bound shortcuts for `action` (supports multiple shortcuts per action;
    /// returns empty `Vec` when explicitly unbound).
    pub fn shortcuts_for(&self, action: AppAction) -> Vec<Shortcut> {
        if let Some(specs) = self.keybindings.get(action.id()) {
            specs.iter().filter_map(|s| Shortcut::parse(s)).collect()
        } else {
            Shortcut::parse(action.default_shortcut()).into_iter().collect()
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

    pub fn match_action(&self, ks: &gpui::Keystroke) -> Option<AppAction> {
        AppAction::ALL.iter().copied().find(|&action| {
            self.shortcuts_for(action)
                .iter()
                .any(|sc| sc.matches_keystroke(ks))
        })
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
                // Migrate legacy single `theme` field into separate light_theme / dark_theme
                if let Some(legacy) = cfg.theme.take() {
                    let th = crate::ui::theme::Theme::by_name(&legacy);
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
        let t_light = crate::ui::theme::Theme::resolve("auto", "github-light", "tokyo-night", false);
        let t_dark = crate::ui::theme::Theme::resolve("auto", "github-light", "tokyo-night", true);
        assert_eq!(t_light.id, "github-light");
        assert!(!t_light.dark);
        assert_eq!(t_dark.id, "tokyo-night");
        assert!(t_dark.dark);
        assert_eq!(
            crate::ui::theme::Theme::resolve("light", "catppuccin-latte", "gruvbox-dark", true).id,
            "catppuccin-latte"
        );
    }
}
