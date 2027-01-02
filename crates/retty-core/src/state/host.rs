#![allow(dead_code)]
use crate::config::{chain_jump_hosts, AppConfig, HostBackend, HostConfig};
use crate::discovery::{
    discover_local_ssh_config, discovered_from_remote_ssh_config, DiscoveredRemote,
};
use crate::git::{
    create_worktree, list_worktrees_via_herdr_client, list_worktrees_with_rex_pool,
    match_worktree_for_cwd, normalize_path_key, remove_worktree, GitRepoWorktrees, GitWorktree,
    HostGitTarget,
};
use crate::herdr::client::{
    HerdrClient, HERDR_APP_DOC_NAME, RETTY_LAYOUT_DOC_NAME, SHEPRD_SPACES_DOC_NAME,
};
use crate::herdr::compat::{
    apply_layout_to_herdr_app_doc, apply_layout_to_sheprd_doc, derive_herdr_space_name,
    format_herdr_where_label, merge_herdr_docs, HerdrAppDoc, HerdrSessionOrigin, SheprdSpacesDoc,
};
use crate::herdr::layout::HerdrHostLayout;
use crate::herdr::protocol::{ChannelPacket, HcEventMsg, HcForeground, HcStatus, HcTerminal};
use crate::rex::control::{local_peer_summary, ControlClient};
use crate::rex::data::{
    run_block_stream, LiveTerminalState, RenderPacer, StreamStatus, STREAM_DRAIN_MAX_BYTES,
    STREAM_DRAIN_MAX_PACKETS,
};
use crate::rex::upload::{
    sanitize_upload_filename, upload_to_rex_terminal, upload_via_ssh_fallback, UploadFile,
};
use crate::shells::{
    probe_local_shells, probe_remote_shells_via_herdr, probe_remote_shells_via_rex_http,
    probe_remote_shells_via_ssh, HostShellCatalog, ShellProfile,
};
use crate::theme::TerminalThemeSpec;
use crate::rex::protocol::{
    status_rank, AttachResult, BootstrapResult, ClientListResult, ClientRecord, ProcessResult,
    ProgramStatus, ProgramStatusList, PwdResult, RemoteHostList, SessionList, SessionSummary,
    SessionView, TicketResult, TitleResult, WindowView, SHELL_FLAVOR, TERMINAL_CREATOR,
    TERMINAL_SUBPROTOCOL,
};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, RwLock};
use tokio::sync::{mpsc, watch, Mutex};
use tokio::time::{sleep, Duration};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConnStatus {
    Connecting,
    Online,
    Offline,
}

/// Official Rex Server installation documentation URL.
pub const REX_INSTALL_GUIDE_URL: &str = "https://www.superlogical.com/rex/docs/installation";
/// Official `herdr-core` website & installation documentation URL.
pub const HERDR_CORE_INSTALL_GUIDE_URL: &str = "https://herdr.dev/";
/// Quick Linux/macOS install command for Rex Server.
pub const REX_UNIX_INSTALL_CMD: &str =
    "curl -fsSL https://pkgs.superlogical.com/rex/install.sh | sh && rex server install";
/// Quick Windows PowerShell install command for Rex Server.
pub const REX_WINDOWS_INSTALL_CMD: &str = "winget source add --name rex --arg https://pkgs.superlogical.com/rex/winget --type Microsoft.Rest --explicit; winget install Superlogical.RexServer --source rex --installer-type msi; rex server install";
/// Quick Linux/macOS install command for `herdr-core`.
pub const HERDR_CORE_UNIX_INSTALL_CMD: &str =
    "curl -fsSL https://releases.herdr.dev/core/install.sh | sh";
/// Quick Windows PowerShell install command for `herdr-core`.
pub const HERDR_CORE_WINDOWS_INSTALL_CMD: &str =
    "irm https://releases.herdr.dev/core/install.ps1 | iex";

/// Live state snapshot of an in-flight or completed one-click SSH server installation.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct ServerInstallTaskSnapshot {
    pub task_id: u64,
    pub host_id: String,
    pub backend: HostBackend,
    pub running: bool,
    pub succeeded: Option<bool>,
    pub exit_code: Option<i32>,
    /// Accumulated ANSI-stripped terminal output log (capped at 128 KiB).
    pub log: String,
}

const SERVER_INSTALL_LOG_MAX_BYTES: usize = 128 * 1024;

/// Strip ANSI CSI/OSC escape sequences from raw SSH bytes and append them cleanly into `log`,
/// folding carriage-return progress bar updates (`\r`) onto the current line.
pub(crate) fn append_install_log_chunk(log: &mut String, chunk: &[u8]) {
    let raw = String::from_utf8_lossy(chunk);
    let bytes = raw.as_bytes();
    let mut cleaned = String::with_capacity(raw.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == 0x1b {
            if i + 1 < bytes.len() && bytes[i + 1] == b'[' {
                // CSI sequence: ESC [ ... <0x40..=0x7e>
                i += 2;
                while i < bytes.len() && !(0x40..=0x7e).contains(&bytes[i]) {
                    i += 1;
                }
                if i < bytes.len() {
                    i += 1;
                }
                continue;
            } else if i + 1 < bytes.len() && bytes[i + 1] == b']' {
                // OSC sequence: ESC ] ... BEL or ST (ESC \)
                i += 2;
                while i < bytes.len() {
                    if bytes[i] == 0x07 {
                        i += 1;
                        break;
                    }
                    if bytes[i] == 0x1b && i + 1 < bytes.len() && bytes[i + 1] == b'\\' {
                        i += 2;
                        break;
                    }
                    i += 1;
                }
                continue;
            } else {
                i += 2.min(bytes.len() - i);
                continue;
            }
        }
        if let Some(ch) = raw[i..].chars().next() {
            cleaned.push(ch);
            i += ch.len_utf8();
        } else {
            i += 1;
        }
    }

    let mut chars = cleaned.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                    log.push('\n');
                } else {
                    // Carriage-return overwrite (e.g. curl progress bar): clear current partial line.
                    if let Some(last_nl) = log.rfind('\n') {
                        log.truncate(last_nl + 1);
                    } else {
                        log.clear();
                    }
                }
            }
            '\x08' => {
                if log.chars().last().is_some_and(|c| c != '\n') {
                    log.pop();
                }
            }
            c if c.is_control() && c != '\n' && c != '\t' => {}
            c => log.push(c),
        }
    }

    if log.len() > SERVER_INSTALL_LOG_MAX_BYTES {
        let mut cut = log.len() - SERVER_INSTALL_LOG_MAX_BYTES;
        while cut < log.len() && !log.is_char_boundary(cut) {
            cut += 1;
        }
        if let Some(nl) = log[cut..].find('\n') {
            cut += nl + 1;
        }
        log.drain(..cut);
    }
}

/// Non-interactive `(unix_sh_cmd, windows_ps_cmd)` commands for one-click SSH server installation.
pub(crate) fn ssh_install_commands_for_backend(backend: HostBackend) -> (&'static str, &'static str) {
    match backend {
        HostBackend::Rex => (
            "sh -c 'if command -v curl >/dev/null 2>&1; then DL=\"curl -fsSL\"; elif command -v fetch >/dev/null 2>&1; then DL=\"fetch -o -\"; elif command -v wget >/dev/null 2>&1; then DL=\"wget -qO-\"; else echo \"Error: curl, fetch, or wget is required\" >&2; exit 1; fi; \
             if [ \"$(id -u)\" -eq 0 ] || sudo -n true 2>/dev/null; then $DL https://pkgs.superlogical.com/rex/install.sh | sh; else echo \"[Retty] Installing Rex for current user (~/.local/bin, no sudo required)...\"; $DL https://pkgs.superlogical.com/rex/install.sh | sh -s -- --user; fi && \
             export PATH=\"$HOME/.local/bin:/opt/homebrew/bin:/usr/local/bin:$PATH\" && \
             if command -v rex >/dev/null 2>&1; then rex version; rex server install || rex server start || true; fi'",
            "powershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass -Command \"winget source add --name rex --arg https://pkgs.superlogical.com/rex/winget --type Microsoft.Rest --explicit; winget install Superlogical.RexServer --source rex --installer-type msi --accept-source-agreements --accept-package-agreements; rex server install\"",
        ),
        HostBackend::HerdrCore => (
            "sh -c 'curl -fsSL https://releases.herdr.dev/core/install.sh | sh && \
             export PATH=\"$HOME/.local/bin:/opt/homebrew/bin:/usr/local/bin:$PATH\" && \
             (hc --version || herdr-core --version || true)'",
            "powershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass -Command \"irm https://releases.herdr.dev/core/install.ps1 | iex\"",
        ),
    }
}

/// Returns `true` when a host connection error clearly indicates that `rex` or `herdr-core` is
/// not installed on the target host (as opposed to SSH authentication, DNS, or network failures).
pub fn is_server_not_installed_error(err: &str) -> bool {
    let low = err.to_ascii_lowercase();
    let is_auth_or_net = [
        "permission denied",
        "authentication failed",
        "too many authentication failures",
        "connection refused",
        "connection timed out",
        "operation timed out",
        "could not resolve hostname",
        "nodename nor servname",
        "no route to host",
        "network is unreachable",
        "host key verification failed",
        "kex_exchange_identification",
    ]
    .iter()
    .any(|needle| low.contains(needle));
    if is_auth_or_net {
        return false;
    }

    [
        "rex was not found on this machine",
        "herdr-core was not found on this machine",
        "herdr-core/hc not found on remote path",
        "could not find local `hc` or `herdr-core` binary",
        "rex: command not found",
        "herdr-core: command not found",
    ]
    .iter()
    .any(|needle| low.contains(needle))
}

#[derive(Clone, Debug, Default)]
pub struct BlockMeta {
    pub session_id: String,
    pub title: String,
    pub pwd: Option<String>,
    pub process: Option<String>,
    pub invoked_path: Option<String>,
    pub argv0: Option<String>,
    pub script: Option<String>,
    pub statuses: Vec<ProgramStatus>,
    pub exited: bool,
    pub unseen: bool,
    /// Fingerprints of completed (`"done"`) Rex status records already acknowledged on focus
    /// (keyed by `ProgramStatus.id`), so background `program_status` refreshes never resurrect
    /// a cleared `"done"` badge while `"blocked"` / `"error"` records remain visible.
    pub seen_done: HashMap<Option<String>, String>,
    /// Epoch milliseconds of the most recent status/title/process activity (for secondary recency sorting).
    pub last_activity_ms: u64,
    /// Live foreground process PID reported by Rex (`process.foreground.pid`), when available.
    pub foreground_pid: Option<i32>,
    /// Live ancestor PIDs of the foreground process (`process.ancestors[].pid`), when available.
    pub ancestor_pids: Vec<i32>,
    /// Live ancestor process names (`process.ancestors[].name`), when available.
    pub ancestor_names: Vec<String>,
}

fn done_status_fingerprint(st: &ProgramStatus) -> String {
    format!(
        "{}|{}|{}",
        st.updated_at,
        st.title.as_deref().unwrap_or(""),
        st.msg.as_deref().unwrap_or("")
    )
}

impl BlockMeta {
    /// Acknowledge all currently completed (`"done"`) status records on focus, downgrading them
    /// to `"idle"` so their completion badge clears while leaving `"blocked"`, `"error"`, and
    /// `"working"` records untouched. Returns `true` if any status or `unseen` changed.
    pub fn acknowledge_done_on_focus(&mut self) -> bool {
        let mut changed = false;
        if self.unseen {
            self.unseen = false;
            changed = true;
        }
        for st in &mut self.statuses {
            if st.state == "done" {
                self.seen_done
                    .insert(st.id.clone(), done_status_fingerprint(st));
                st.state = "idle".to_string();
                changed = true;
            }
        }
        changed
    }

    /// Re-apply previously acknowledged `"done"` fingerprints after refreshing Rex `program_status`
    /// records, and prune stale entries whose record moved on to a non-`"done"` state.
    pub fn apply_seen_done_mask(&mut self) {
        for st in &mut self.statuses {
            if st.state == "done" {
                let fp = done_status_fingerprint(st);
                if self.seen_done.get(&st.id).map(String::as_str) == Some(fp.as_str()) {
                    st.state = "idle".to_string();
                }
            } else {
                self.seen_done.remove(&st.id);
            }
        }
    }
    /// Returns `true` when an OSC 7501 `ProgramStatus` record belongs to the currently active
    /// foreground process tree (either `foreground_pid` or one of `ancestor_pids`).
    /// When `owner.pid` or foreground process-tree PIDs are unavailable (e.g. `herdr-core` or
    /// older Rex builds), falls back to allowing active `"working"`/`"blocked"` records or any
    /// record when foreground is not a plain shell.
    pub fn status_belongs_to_live_tree(&self, st: &ProgramStatus) -> bool {
        if let Some(owner) = st.owner.as_ref() {
            if owner.pid > 0 && (self.foreground_pid.is_some() || !self.ancestor_pids.is_empty()) {
                return self.foreground_pid == Some(owner.pid)
                    || self.ancestor_pids.contains(&owner.pid);
            }
        }
        !self.foreground_is_plain_shell() || matches!(st.state.as_str(), "working" | "blocked")
    }

    /// Prune stale status records whose `owner.pid` is no longer part of the live foreground
    /// process tree (`foreground_pid` or `ancestor_pids`).
    pub fn prune_dead_owner_statuses(&mut self) {
        if self.foreground_pid.is_none() && self.ancestor_pids.is_empty() {
            return;
        }
        let fg_pid = self.foreground_pid;
        let ancestors = &self.ancestor_pids;
        self.statuses.retain(|st| {
            let Some(owner) = st.owner.as_ref() else {
                return true;
            };
            if owner.pid <= 0 {
                return true;
            }
            fg_pid == Some(owner.pid) || ancestors.contains(&owner.pid)
        });
    }

    pub fn top_status(&self) -> Option<&ProgramStatus> {
        self.statuses
            .iter()
            .filter(|s| self.status_belongs_to_live_tree(s))
            .max_by_key(|s| status_rank(&s.state))
            .filter(|s| status_rank(&s.state) > 0)
    }

    /// Most relevant status record, including `idle` records (ordered by priority then `updated_at`).
    pub fn primary_status(&self) -> Option<&ProgramStatus> {
        self.statuses
            .iter()
            .filter(|s| self.status_belongs_to_live_tree(s))
            .max_by_key(|s| {
                let ts = parse_rfc3339_ms(&s.updated_at).unwrap_or(0);
                (status_rank(&s.state), ts)
            })
    }

    /// Authoritative status update timestamp in epoch ms (matching Rex's `record.updated_at`,
    /// falling back to `last_activity_ms` for `herdr-core` or non-status blocks).
    pub fn status_updated_ms(&self) -> u64 {
        if let Some(st) = self.primary_status() {
            if let Some(ts) = parse_rfc3339_ms(&st.updated_at) {
                return ts;
            }
        }
        let newest = self
            .statuses
            .iter()
            .filter_map(|r| parse_rfc3339_ms(&r.updated_at))
            .max()
            .unwrap_or(0);
        if newest > 0 {
            newest
        } else {
            self.last_activity_ms
        }
    }

    /// Returns `true` when the live foreground process is a plain interactive shell
    /// (e.g. `zsh`, `bash`, `fish`, `pwsh`) rather than a running CLI tool or AI agent.
    pub fn foreground_is_plain_shell(&self) -> bool {
        if self.script.as_deref().and_then(extract_script_program).is_some() {
            return false;
        }
        self.process
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .is_some_and(is_plain_shell_name)
    }

    /// Returns `true` when any live OSC 7501 status record is actively `"working"` or `"blocked"`.
    pub fn has_active_program_status(&self) -> bool {
        self.statuses.iter().any(|s| {
            self.status_belongs_to_live_tree(s) && matches!(s.state.as_str(), "working" | "blocked")
        })
    }

    pub fn task_title(&self) -> Option<&str> {
        self.statuses.iter().find_map(|s| {
            if !self.status_belongs_to_live_tree(s) {
                return None;
            }
            s.title.as_deref().filter(|t| !t.trim().is_empty())
        })
    }

    pub fn app(&self) -> Option<&str> {
        self.statuses.iter().find_map(|s| {
            if !self.status_belongs_to_live_tree(s) {
                return None;
            }
            s.effective_app.as_deref().or(s.app.as_deref())
        })
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PeerClientInfo {
    pub client_id: String,
    pub name: Option<String>,
    pub label: Option<String>,
    pub platform: Option<String>,
    pub kind: Option<String>,
}

impl PeerClientInfo {
    pub fn from_record(rec: ClientRecord) -> Self {
        let info = rec.info.unwrap_or_default();
        Self {
            client_id: rec.client_id,
            name: info.name.filter(|s| !s.trim().is_empty()),
            label: info.label.filter(|s| !s.trim().is_empty()),
            platform: info.platform.filter(|s| !s.trim().is_empty()),
            kind: info.kind.filter(|s| !s.trim().is_empty()),
        }
    }

    /// Format a compact, human-readable peer label, e.g. `Retty (zfu-PC · Windows)` or `Rex (zfu-macbook-pro · macOS)`.
    pub fn display_summary(&self) -> String {
        let platform_pretty = self.platform.as_deref().and_then(|p| match p.trim().to_ascii_lowercase().as_str() {
            "macos" | "darwin" => Some("macOS"),
            "windows" | "win32" => Some("Windows"),
            "linux" => Some("Linux"),
            "ios" => Some("iOS"),
            "android" => Some("Android"),
            "other" | "unknown" | "" => None,
            _ => Some(p.trim()),
        });
        let app = self
            .name
            .as_deref()
            .or_else(|| self.kind.as_deref().filter(|k| *k != "app"))
            .unwrap_or("Client");
        let label = self.label.as_deref().map(str::trim).filter(|s| !s.is_empty());
        match (label, platform_pretty) {
            (Some(l), Some(p))
                if !l.eq_ignore_ascii_case(p)
                    && !l.eq_ignore_ascii_case(app)
                    && !l.to_ascii_lowercase().contains(&p.to_ascii_lowercase()) =>
            {
                format!("{app} ({l} · {p})")
            }
            (Some(l), _) if !l.eq_ignore_ascii_case(app) => format!("{app} ({l})"),
            (_, Some(p)) => format!("{app} ({p})"),
            _ => app.to_string(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorktreePaneRef {
    pub session_id: String,
    pub session_label: String,
    pub window_id: String,
    pub block_id: String,
    pub tab_title: String,
    pub pane_title: String,
    pub program: String,
    pub state: Option<String>,
}

#[derive(Clone, Debug)]
pub struct HostSnapshot {
    pub config: HostConfig,
    pub status: ConnStatus,
    pub error: Option<String>,
    pub active_url: String,
    /// True when the currently active (or connecting) route is the host's configured `backup_url`.
    pub using_backup: bool,
    pub sessions: Vec<SessionSummary>,
    pub views: HashMap<String, SessionView>,
    pub blocks: HashMap<String, BlockMeta>,
    /// This Retty client's own ID on the host (Rex `client_id` or `herdr-core` peer summary).
    pub self_client_id: Option<String>,
    /// Connected peer clients reported by Rex `client.list` (`client_id -> PeerClientInfo`).
    pub clients: HashMap<String, PeerClientInfo>,
    /// Discovered Git repositories and their worktrees on this host, keyed by `normalize_path_key(repo_root)`.
    pub git_repos: HashMap<String, GitRepoWorktrees>,
    /// Normalized `cwd` -> `Some(repo_key)` (or `None` for non-git dirs) for fast UI lookup.
    pub cwd_to_repo: HashMap<String, Option<String>>,
    /// Discovered OS and available shell / WSL profiles on this host (local or remote).
    pub shell_catalog: HostShellCatalog,
    /// Latest host CPU and memory utilization sample (populated when sidebar metrics are enabled).
    pub metrics: Option<crate::host_metrics::HostMetrics>,
}

impl HostSnapshot {
    pub fn new(config: HostConfig) -> Self {
        let active_url = config.transport_url();
        Self {
            config,
            status: ConnStatus::Connecting,
            error: None,
            active_url,
            using_backup: false,
            sessions: Vec::new(),
            views: HashMap::new(),
            blocks: HashMap::new(),
            self_client_id: None,
            clients: HashMap::new(),
            git_repos: HashMap::new(),
            cwd_to_repo: HashMap::new(),
            shell_catalog: HostShellCatalog::default(),
            metrics: None,
        }
    }

    /// Returns the currently active transport URL (primary or active backup failover route).
    pub fn active_transport_url(&self) -> String {
        if !self.active_url.trim().is_empty() {
            self.active_url.clone()
        } else {
            self.config.transport_url()
        }
    }

    /// Resolve the Git repository and specific worktree for a block's `cwd`.
    pub fn worktree_for_cwd(&self, cwd: &str) -> Option<(&GitRepoWorktrees, &GitWorktree)> {
        let mut clean = normalize_pwd_path(cwd)?;
        if (self.config.is_local_rex() || self.config.is_local_herdr_core())
            && (clean == "~" || clean.starts_with("~/"))
        {
            if let Some(home) = dirs::home_dir() {
                clean = if clean == "~" {
                    home.to_string_lossy().to_string()
                } else {
                    home.join(&clean[2..]).to_string_lossy().to_string()
                };
            }
        }
        let norm = normalize_path_key(&clean);
        if norm.is_empty() {
            return None;
        }
        if let Some(Some(repo_key)) = self.cwd_to_repo.get(&norm) {
            if let Some(repo) = self.git_repos.get(repo_key) {
                if let Some(wt) = match_worktree_for_cwd(repo, &clean) {
                    return Some((repo, wt));
                }
            }
        }
        // Fallback: prefix match against any known repo on this host (covers subdirectories
        // before their own probe completes).
        let mut best: Option<(&GitRepoWorktrees, &GitWorktree, usize)> = None;
        for repo in self.git_repos.values() {
            if let Some(wt) = match_worktree_for_cwd(repo, &clean) {
                let len = normalize_path_key(&wt.path).len();
                if best.is_none_or(|(_, _, prev)| len > prev) {
                    best = Some((repo, wt, len));
                }
            }
        }
        best.map(|(r, w, _)| (r, w))
    }

    /// Collect all distinct Git repositories active across the blocks in `session_id`,
    /// preserving the order they first appear in the session's windows.
    pub fn session_git_repos(&self, session_id: &str) -> Vec<&GitRepoWorktrees> {
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        if let Some(view) = self.views.get(session_id) {
            for win in &view.windows {
                for blk in win.terminal_blocks() {
                    if let Some(pwd) = self.blocks.get(&blk.block_id).and_then(|m| m.pwd.as_deref()) {
                        if let Some((repo, _)) = self.worktree_for_cwd(pwd) {
                            let key = normalize_path_key(&repo.repo_root);
                            if seen.insert(key) {
                                out.push(repo);
                            }
                        }
                    }
                }
            }
        }
        out
    }

    /// Count how many tabs (windows) in `session_id` currently have at least one pane inside `wt_path`.
    pub fn session_tabs_in_worktree(&self, session_id: &str, wt_path: &str) -> Vec<String> {
        let wt_norm = normalize_path_key(wt_path);
        let mut win_ids = Vec::new();
        let Some(view) = self.views.get(session_id) else {
            return win_ids;
        };
        for win in &view.windows {
            let mut matched = false;
            for blk in win.terminal_blocks() {
                if let Some(pwd) = self.blocks.get(&blk.block_id).and_then(|m| m.pwd.as_deref()) {
                    if let Some((_, wt)) = self.worktree_for_cwd(pwd) {
                        if normalize_path_key(&wt.path) == wt_norm {
                            matched = true;
                            break;
                        }
                    }
                }
            }
            if matched {
                win_ids.push(win.window_id.clone());
            }
        }
        win_ids
    }

    /// Collect all live terminal panes on this host whose `cwd` belongs to `wt_path`,
    /// ordering panes from `prefer_session_id` first.
    pub fn panes_in_worktree(
        &self,
        wt_path: &str,
        prefer_session_id: Option<&str>,
    ) -> Vec<WorktreePaneRef> {
        let wt_norm = normalize_path_key(wt_path);
        let mut out = Vec::new();
        let ordered_sessions = self
            .sessions
            .iter()
            .filter(|s| prefer_session_id == Some(s.session_id.as_str()))
            .chain(
                self.sessions
                    .iter()
                    .filter(|s| prefer_session_id != Some(s.session_id.as_str())),
            );
        for sess in ordered_sessions {
            let Some(view) = self.views.get(&sess.session_id) else {
                continue;
            };
            let s_label = if sess.label.trim().is_empty() {
                "Default".to_string()
            } else {
                sess.label.clone()
            };
            for win in &view.windows {
                let rep_meta = representative_block(win, &self.blocks)
                    .and_then(|id| self.blocks.get(&id));
                let tab_title = window_title(win, rep_meta);
                for blk in win.terminal_blocks() {
                    let meta = self.blocks.get(&blk.block_id);
                    let Some(pwd) = meta.and_then(|m| m.pwd.as_deref()) else {
                        continue;
                    };
                    if let Some((_, wt)) = self.worktree_for_cwd(pwd) {
                        if normalize_path_key(&wt.path) == wt_norm {
                            out.push(WorktreePaneRef {
                                session_id: sess.session_id.clone(),
                                session_label: s_label.clone(),
                                window_id: win.window_id.clone(),
                                block_id: blk.block_id.clone(),
                                tab_title: tab_title.clone(),
                                pane_title: block_title(meta),
                                program: program_name(meta),
                                state: meta
                                    .and_then(|m| m.top_status())
                                    .map(|st| st.state.clone()),
                            });
                        }
                    }
                }
            }
        }
        out
    }

    /// Resolve a human-readable label for the OTHER client that currently owns `block_id`'s size.
    /// Returns `None` if this client owns it or no owner is recorded.
    pub fn block_peer_owner_label(&self, session_id: &str, block_id: &str) -> Option<String> {
        let view = self.views.get(session_id)?;
        let owner = view
            .windows
            .iter()
            .flat_map(|w| w.blocks())
            .find(|b| b.block_id == block_id)
            .and_then(|b| b.owner.as_deref())?;
        if owner.is_empty() {
            return None;
        }
        if self.self_client_id.as_deref() == Some(owner) {
            return None;
        }
        if let Some(peer) = self.clients.get(owner) {
            return Some(peer.display_summary());
        }
        if !owner.starts_with("client:") {
            // `herdr-core` stores human-readable peer labels directly in `block_owners`.
            return Some(owner.to_string());
        }
        None
    }
}

#[derive(Clone, Debug)]
pub enum FileAttachment {
    /// An existing file or folder on the local machine.
    LocalPath(std::path::PathBuf),
    /// In-memory file bytes (e.g. an image copied to the clipboard).
    Bytes { name: String, bytes: Vec<u8> },
}

pub enum HostCommand {
    Reconnect { host_id: String },
    AddHost { config: HostConfig },
    UpdateHost { config: HostConfig },
    MoveHost { host_id: String, to_index: usize },
    RemoveHost { host_id: String },
    ImportHosts { from_host_id: String },
    /// Discover remote hosts from one specific online host (Rex or herdr-core), or from all online hosts + local ~/.ssh/config when `None`.
    DiscoverRemotes { from_host_id: Option<String> },
    /// Push the active terminal theme & dark/light scheme to all running terminal processes (Rex `set_theme` & herdr-core `FACTS`).
    ApplyTerminalTheme { theme: TerminalThemeSpec },
    /// Re-query available shells and WSL distros on a local or remote host.
    RefreshShellProfiles { host_id: String },
    NewSession { host_id: String, label: Option<String>, shell: Option<ShellProfile> },
    NewWindow { host_id: String, session_id: String, anchor_block_id: Option<String>, shell: Option<ShellProfile> },
    NewWindowAtCwd { host_id: String, session_id: String, cwd: String, shell: Option<ShellProfile> },
    CreateWorktree {
        request_id: u64,
        host_id: String,
        session_id: String,
        repo_root: String,
        branch: String,
        target_path: String,
        open_in_new_tab: bool,
    },
    RemoveWorktree {
        request_id: u64,
        host_id: String,
        session_id: String,
        repo_root: String,
        worktree_path: String,
        force: bool,
        close_tabs: bool,
    },
    RefreshWorktrees { host_id: String, cwd: String },
    NewFloatingPane {
        host_id: String,
        session_id: String,
        window_id: Option<String>,
        anchor_block_id: Option<String>,
        shell: Option<ShellProfile>,
    },
    FloatBlock {
        host_id: String,
        session_id: String,
        window_id: Option<String>,
        block_id: String,
    },
    UnfloatBlock {
        host_id: String,
        session_id: String,
        block_id: String,
        anchor_tiled_block_id: Option<String>,
    },
    RaiseLayer { host_id: String, session_id: String, layer_id: String },
    ResizeLayer { host_id: String, session_id: String, layer_id: String, bounds: [f64; 4] },
    SplitBlock { host_id: String, session_id: String, anchor_block_id: String, direction: String, shell: Option<ShellProfile> },
    CloseBlock { host_id: String, session_id: String, block_id: String },
    CloseWindow { host_id: String, session_id: String, window_id: String },
    CloseSession { host_id: String, session_id: String },
    ZoomBlock { host_id: String, session_id: String, block_id: String },
    FocusWindow { host_id: String, session_id: String, window_id: String },
    FocusBlock { host_id: String, session_id: String, block_id: String },
    OwnBlock { host_id: String, session_id: String, block_id: String },
    TakeOverBlock { host_id: String, session_id: String, block_id: String, cols: u16, rows: u16, cell_w: u32, cell_h: u32 },
    ResizeBlock { host_id: String, session_id: String, block_id: String, cols: u16, rows: u16, cell_w: u32, cell_h: u32 },
    RenameSession { host_id: String, session_id: String, label: String },
    RenameWindow { host_id: String, session_id: String, window_id: String, label: String },
    RenameBlock { host_id: String, session_id: String, block_id: String, label: String },
    WriteBlock { host_id: String, session_id: String, block_id: String, text: String },
    PasteBlock { host_id: String, session_id: String, block_id: String, text: String },
    ClearBlock { host_id: String, session_id: String, block_id: String },
    /// Paste/drop local files or clipboard images into a terminal (pasting local paths directly on local hosts, or uploading to remote Rex / herdr-core hosts).
    AttachFiles { host_id: String, session_id: String, block_id: String, items: Vec<FileAttachment> },
    WheelBlock { host_id: String, session_id: String, block_id: String, x: u16, y: u16, delta_y: i32 },
    MoveBlock { host_id: String, session_id: String, block_id: String, anchor_block_id: String, direction: String, side: String },
    SwapBlocks { host_id: String, session_id: String, block_id: String, other_block_id: String },
    ResizePane {
        host_id: String,
        session_id: String,
        direction: String,
        before_block_id: String,
        after_block_id: String,
        ratio: f64,
    },
    BreakPaneToNewWindow { host_id: String, session_id: String, block_id: String },
    MoveWindow { host_id: String, session_id: String, window_id: String, before_window_id: Option<String> },
    MoveSession { host_id: String, session_id: String, before_session_id: Option<String> },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorktreeOpResult {
    pub request_id: u64,
    pub ok: bool,
    pub message: Option<String>,
}

struct GitProbeEntry {
    checked_at: std::time::Instant,
    in_flight: bool,
}

#[derive(Clone, Copy, Debug, Default)]
struct HerdrSyncTargets {
    herdr_app: bool,
    sheprd: bool,
    retty_meta: bool,
}

impl HerdrSyncTargets {
    fn none() -> Self {
        Self::default()
    }

    fn retty_only() -> Self {
        Self {
            herdr_app: false,
            sheprd: false,
            retty_meta: true,
        }
    }

    fn for_origin(origin: HerdrSessionOrigin, with_retty_meta: bool) -> Self {
        match origin {
            HerdrSessionOrigin::HerdrApp => Self {
                herdr_app: true,
                sheprd: false,
                retty_meta: with_retty_meta,
            },
            HerdrSessionOrigin::Sheprd => Self {
                herdr_app: false,
                sheprd: true,
                retty_meta: with_retty_meta,
            },
            HerdrSessionOrigin::RettyFallback => Self {
                herdr_app: false,
                sheprd: false,
                retty_meta: true,
            },
        }
    }

    fn any(self) -> bool {
        self.herdr_app || self.sheprd || self.retty_meta
    }
}

struct HerdrHostRuntime {
    client: Arc<Mutex<Option<HerdrClient>>>,
    layout: Arc<Mutex<HerdrHostLayout>>,
    terminals: Arc<Mutex<HashMap<String, HcTerminal>>>,
    attached_channels: Arc<Mutex<HashMap<String, u32>>>,
    /// Number of in-flight `terminal.run` requests (`NewSession`/`NewWindow`/`NewFloatingPane`/`SplitBlock`).
    /// While > 0, `sync_herdr_snapshot` defers `reconcile()` so `events.subscribe` `"created"` events
    /// can never prematurely dump a brand-new Session/Split terminal into `Default` as a tab.
    pending_creates: Arc<std::sync::atomic::AtomicUsize>,
    /// Official `herdr-app` document cache & version (default write target for new Retty sessions).
    herdr_app_doc: Arc<Mutex<Option<HerdrAppDoc>>>,
    herdr_app_version: Arc<Mutex<u64>>,
    /// Sheprd `sheprd.spaces` document cache & version (read + write-back only for Sheprd-origin sessions).
    sheprd_doc: Arc<Mutex<Option<SheprdSpacesDoc>>>,
    sheprd_version: Arc<Mutex<u64>>,
    /// Retty sidecar `retty-layout` document cache & version (peer owners, floats, legacy sessions).
    retty_doc_name: String,
    retty_version: Arc<Mutex<u64>>,
    doc_supported: Arc<std::sync::atomic::AtomicBool>,
    doc_lock: Arc<Mutex<()>>,
}

struct PendingCreateGuard(Arc<std::sync::atomic::AtomicUsize>);

impl PendingCreateGuard {
    fn acquire(counter: &Arc<std::sync::atomic::AtomicUsize>) -> Self {
        counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Self(counter.clone())
    }
}

impl Drop for PendingCreateGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

enum HostDriver {
    Rex(Arc<Mutex<Option<ControlClient>>>),
    Herdr(Arc<HerdrHostRuntime>),
}

struct RunningHost {
    driver: HostDriver,
    cancel: watch::Sender<bool>,
    reconnect_tx: mpsc::UnboundedSender<()>,
}

struct RunningTerminal {
    state: Arc<LiveTerminalState>,
    cancel: watch::Sender<bool>,
}

/// Central Rex & herdr-core client backend running on a dedicated Tokio runtime, sharing read-only
/// snapshots with the GPUI UI thread and notifying it whenever state or any terminal changes.
pub struct Backend {
    pub rt: tokio::runtime::Runtime,
    snapshots: Arc<RwLock<Vec<HostSnapshot>>>,
    running_hosts: Arc<Mutex<HashMap<String, RunningHost>>>,
    terminals: Arc<std::sync::Mutex<HashMap<(String, String), RunningTerminal>>>,
    cmd_tx: mpsc::UnboundedSender<HostCommand>,
    pub ui_notify_rx: async_channel::Receiver<()>,
    ui_notify_tx: async_channel::Sender<()>,
    /// Dedicated channel for per-terminal VT frame updates so streaming output in a single pane
    /// never triggers a full `HostSnapshot` deep-clone or `WorkspaceView` sidebar/tab-bar redraw.
    pub term_dirty_rx: async_channel::Receiver<(String, String)>,
    term_dirty_tx: async_channel::Sender<(String, String)>,
    default_theme: Arc<RwLock<TerminalThemeSpec>>,
    discovered: Arc<RwLock<Vec<DiscoveredRemote>>>,
    discovering: Arc<RwLock<bool>>,
    git_probes: Arc<std::sync::Mutex<HashMap<(String, String), GitProbeEntry>>>,
    git_probe_sem: Arc<tokio::sync::Semaphore>,
    last_worktree_op: Arc<std::sync::Mutex<Option<WorktreeOpResult>>>,
    server_install_tasks: Arc<std::sync::Mutex<HashMap<u64, ServerInstallTaskSnapshot>>>,
    server_install_cancel: Arc<std::sync::Mutex<HashMap<u64, tokio::sync::oneshot::Sender<()>>>>,
    next_server_install_id: std::sync::atomic::AtomicU64,
    pub rex_fs: Arc<crate::rex::fs::RexFsPool>,
    metrics_enabled: Arc<std::sync::atomic::AtomicBool>,
    metrics_wake: Arc<tokio::sync::Notify>,
    metrics_prev_ticks: Arc<std::sync::Mutex<HashMap<String, crate::host_metrics::CpuTickSample>>>,
    metrics_cache: Arc<std::sync::Mutex<HashMap<String, crate::host_metrics::HostMetrics>>>,
}

impl Backend {
    pub fn start(mut initial_config: AppConfig, default_theme: TerminalThemeSpec) -> Arc<Self> {
        initial_config.deduplicate_hosts();
        std::thread::spawn(crate::ssh::cleanup_orphaned_ssh_sockets);
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .worker_threads(4)
            .thread_name("retty-io")
            .build()
            .expect("create tokio runtime");

        let (ui_notify_tx, ui_notify_rx) = async_channel::bounded(16);
        let (term_dirty_tx, term_dirty_rx) = async_channel::bounded(128);
        let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel();

        let initial_snaps: Vec<HostSnapshot> = initial_config
            .hosts
            .iter()
            .cloned()
            .map(HostSnapshot::new)
            .collect();

        let initial_metrics_enabled =
            crate::config::HostMetricsStyle::from_str_lossy(&initial_config.host_metrics_style)
                != crate::config::HostMetricsStyle::Off;
        let backend = Arc::new(Self {
            rt,
            snapshots: Arc::new(RwLock::new(initial_snaps)),
            running_hosts: Arc::new(Mutex::new(HashMap::new())),
            terminals: Arc::new(std::sync::Mutex::new(HashMap::new())),
            cmd_tx,
            ui_notify_rx,
            ui_notify_tx,
            term_dirty_rx,
            term_dirty_tx,
            default_theme: Arc::new(RwLock::new(default_theme)),
            discovered: Arc::new(RwLock::new(Vec::new())),
            discovering: Arc::new(RwLock::new(false)),
            git_probes: Arc::new(std::sync::Mutex::new(HashMap::new())),
            git_probe_sem: Arc::new(tokio::sync::Semaphore::new(2)),
            last_worktree_op: Arc::new(std::sync::Mutex::new(None)),
            server_install_tasks: Arc::new(std::sync::Mutex::new(HashMap::new())),
            server_install_cancel: Arc::new(std::sync::Mutex::new(HashMap::new())),
            next_server_install_id: std::sync::atomic::AtomicU64::new(1),
            rex_fs: Arc::new(crate::rex::fs::RexFsPool::new()),
            metrics_enabled: Arc::new(std::sync::atomic::AtomicBool::new(initial_metrics_enabled)),
            metrics_wake: Arc::new(tokio::sync::Notify::new()),
            metrics_prev_ticks: Arc::new(std::sync::Mutex::new(HashMap::new())),
            metrics_cache: Arc::new(std::sync::Mutex::new(HashMap::new())),
        });

        // Register SSH credentials (target + multi-hop jump passwords) in memory and start host loops
        for cfg in initial_config.hosts {
            crate::ssh::set_host_auth(&cfg);
            backend.spawn_host_loop(cfg);
        }

        // Command dispatcher loop: input/resize commands execute sequentially in FIFO order so
        // keystrokes, mouse events, wheel ticks, and own+resize never race or reorder.
        let b = backend.clone();
        backend.rt.spawn(async move {
            while let Some(cmd) = cmd_rx.recv().await {
                let ordered = matches!(
                    cmd,
                    HostCommand::WriteBlock { .. }
                        | HostCommand::PasteBlock { .. }
                        | HostCommand::ClearBlock { .. }
                        | HostCommand::WheelBlock { .. }
                        | HostCommand::OwnBlock { .. }
                        | HostCommand::TakeOverBlock { .. }
                        | HostCommand::ResizeBlock { .. }
                );
                if ordered {
                    b.handle_command(cmd).await;
                } else {
                    let b2 = b.clone();
                    tokio::spawn(async move {
                        b2.handle_command(cmd).await;
                    });
                }
            }
        });

        // Lightweight background poller for sidebar host CPU/MEM utilization (dormant when Off).
        let bm = backend.clone();
        backend.rt.spawn(async move {
            bm.run_host_metrics_loop().await;
        });

        backend
    }

    /// Enable or disable background host CPU/MEM telemetry polling.
    /// When disabled (`HostMetricsStyle::Off`), stops all polling immediately and clears cached metrics.
    pub fn set_host_metrics_enabled(&self, enabled: bool) {
        let prev = self
            .metrics_enabled
            .swap(enabled, std::sync::atomic::Ordering::SeqCst);
        if enabled {
            if !prev {
                self.metrics_wake.notify_one();
            }
        } else {
            if let Ok(mut ticks) = self.metrics_prev_ticks.lock() {
                ticks.clear();
            }
            if let Ok(mut cache) = self.metrics_cache.lock() {
                cache.clear();
            }
            let mut cleared = false;
            if let Ok(mut snaps) = self.snapshots.write() {
                for h in snaps.iter_mut() {
                    if h.metrics.take().is_some() {
                        cleared = true;
                    }
                }
            }
            if cleared {
                self.notify_ui();
            }
        }
    }

    fn cached_metrics_for_host(&self, host_id: &str) -> Option<crate::host_metrics::HostMetrics> {
        const HOST_METRICS_CACHE_TTL_MS: u64 = 5 * 60 * 1000;
        if !self.metrics_enabled.load(std::sync::atomic::Ordering::Relaxed) {
            return None;
        }
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        let guard = self.metrics_cache.lock().ok()?;
        let cached = guard.get(host_id)?;
        if now_ms.saturating_sub(cached.updated_at_ms) <= HOST_METRICS_CACHE_TTL_MS {
            Some(cached.clone())
        } else {
            None
        }
    }

    async fn run_host_metrics_loop(self: Arc<Self>) {
        // Brief startup grace period so initial host connections settle first.
        tokio::select! {
            _ = tokio::time::sleep(std::time::Duration::from_secs(2)) => {}
            _ = self.metrics_wake.notified() => {}
        }
        loop {
            if !self.metrics_enabled.load(std::sync::atomic::Ordering::Relaxed) {
                self.metrics_wake.notified().await;
                continue;
            }
            let now_ms = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0);
            let online_hosts: Vec<String> = self
                .snapshots()
                .into_iter()
                .filter(|h| {
                    h.status == ConnStatus::Online
                        && h.metrics
                            .as_ref()
                            .is_none_or(|m| now_ms.saturating_sub(m.updated_at_ms) >= 10_000)
                })
                .map(|h| h.config.id)
                .collect();

            if !online_hosts.is_empty() {
                let mut futs = Vec::with_capacity(online_hosts.len());
                for hid in online_hosts {
                    let prev_tick = self
                        .metrics_prev_ticks
                        .lock()
                        .ok()
                        .and_then(|m| m.get(&hid).copied());
                    let b = self.clone();
                    futs.push(async move {
                        let res = tokio::time::timeout(
                            std::time::Duration::from_secs(5),
                            crate::host_metrics::probe_host_metrics(&b, &hid, prev_tick),
                        )
                        .await
                        .ok()
                        .flatten();
                        (hid, res)
                    });
                }
                let results = futures_util::future::join_all(futs).await;

                if self.metrics_enabled.load(std::sync::atomic::Ordering::Relaxed) {
                    let mut changed = false;
                    for (hid, res) in results {
                        let Some((metrics, next_tick)) = res else {
                            continue;
                        };
                        if let Some(tick) = next_tick {
                            if let Ok(mut map) = self.metrics_prev_ticks.lock() {
                                map.insert(hid.clone(), tick);
                            }
                        }
                        if let Ok(mut cache) = self.metrics_cache.lock() {
                            cache.insert(hid.clone(), metrics.clone());
                        }
                        if let Ok(mut snaps) = self.snapshots.write() {
                            if let Some(h) = snaps.iter_mut().find(|h| h.config.id == hid) {
                                if h.status == ConnStatus::Online {
                                    let visually_changed = match h.metrics.as_ref() {
                                        Some(prev) => {
                                            prev.cpu_percent != metrics.cpu_percent
                                                || prev.mem_percent != metrics.mem_percent
                                        }
                                        None => true,
                                    };
                                    h.metrics = Some(metrics);
                                    if visually_changed {
                                        changed = true;
                                    }
                                }
                            }
                        }
                    }
                    if changed {
                        self.notify_ui();
                    }
                }
            }

            tokio::select! {
                _ = tokio::time::sleep(std::time::Duration::from_secs(15)) => {}
                _ = self.metrics_wake.notified() => {}
            }
        }
    }

    pub fn notify_ui(&self) {
        let _ = self.ui_notify_tx.try_send(());
    }

    pub fn snapshots(&self) -> Vec<HostSnapshot> {
        self.snapshots.read().map(|s| s.clone()).unwrap_or_default()
    }

    pub fn server_install_task(&self, task_id: u64) -> Option<ServerInstallTaskSnapshot> {
        self.server_install_tasks
            .lock()
            .ok()
            .and_then(|m| m.get(&task_id).cloned())
    }

    pub fn cancel_ssh_server_install(&self, task_id: u64) {
        if let Ok(mut cancels) = self.server_install_cancel.lock() {
            if let Some(tx) = cancels.remove(&task_id) {
                let _ = tx.send(());
            }
        }
    }

    /// Run the official `rex` or `herdr-core` installer over the host's configured SSH connection,
    /// streaming live ANSI-cleaned terminal output into `server_install_tasks[task_id]` and
    /// triggering automatic `HostCommand::Reconnect` on success.
    pub fn start_ssh_server_install(self: &Arc<Self>, host_id: &str) -> anyhow::Result<u64> {
        let snap = self
            .snapshots()
            .into_iter()
            .find(|h| h.config.id == host_id)
            .ok_or_else(|| anyhow::anyhow!("Host not found"))?;
        let transport_url = snap.active_transport_url();
        let ssh_target_raw = transport_url
            .strip_prefix("ssh://")
            .ok_or_else(|| anyhow::anyhow!("One-click install requires an ssh:// host"))?
            .to_string();
        let backend = snap.config.backend;
        let server_name = match backend {
            HostBackend::Rex => "Rex Server",
            HostBackend::HerdrCore => "herdr-core",
        };
        let (ssh_display, _) = crate::config::split_ssh_authority_and_jump(&ssh_target_raw);

        let task_id = self
            .next_server_install_id
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let initial = ServerInstallTaskSnapshot {
            task_id,
            host_id: host_id.to_string(),
            backend,
            running: true,
            succeeded: None,
            exit_code: None,
            log: format!("$ ssh {ssh_display}  # Installing {server_name}...\n"),
        };
        if let Ok(mut map) = self.server_install_tasks.lock() {
            map.insert(task_id, initial);
        }
        let (cancel_tx, cancel_rx) = tokio::sync::oneshot::channel();
        if let Ok(mut cancels) = self.server_install_cancel.lock() {
            cancels.insert(task_id, cancel_tx);
        }
        self.notify_ui();

        let this = Arc::clone(self);
        let host_id_owned = host_id.to_string();
        self.rt.spawn(async move {
            let (unix_cmd, win_cmd) = ssh_install_commands_for_backend(backend);

            let run_one = |remote_cmd: &str,
                           cancel_rx: tokio::sync::oneshot::Receiver<()>| {
                let this_c = Arc::clone(&this);
                let ssh_raw = ssh_target_raw.clone();
                let rcmd = remote_cmd.to_string();
                async move {
                    let on_chunk = {
                        let tasks = Arc::clone(&this_c.server_install_tasks);
                        let notify_backend = Arc::clone(&this_c);
                        move |bytes: &[u8]| {
                            if let Ok(mut map) = tasks.lock() {
                                if let Some(entry) = map.get_mut(&task_id) {
                                    append_install_log_chunk(&mut entry.log, bytes);
                                }
                            }
                            notify_backend.notify_ui();
                        }
                    };

                    #[cfg(feature = "mobile-ssh")]
                    {
                        crate::ssh_russh::exec_stream_output_live(&ssh_raw, &rcmd, on_chunk, cancel_rx)
                            .await
                    }

                    #[cfg(not(feature = "mobile-ssh"))]
                    {
                        let (ssh_target, jump_host) =
                            crate::config::split_ssh_authority_and_jump(&ssh_raw);
                        let mut cmd = tokio::process::Command::new("ssh");
                        cmd.arg("-T")
                            .arg("-o")
                            .arg("ConnectTimeout=10")
                            .arg("-o")
                            .arg("ClearAllForwardings=yes");
                        crate::ssh::configure_ssh_auth(&mut cmd, &ssh_raw);
                        if let Some(jump) = jump_host {
                            if let Ok(Some(j)) = crate::config::normalize_jump_host(jump) {
                                cmd.arg("-J").arg(j);
                            }
                        }
                        #[cfg(unix)]
                        if let Some(ctl) = crate::rex::transport::ssh_control_path(&ssh_raw) {
                            cmd.args([
                                "-o",
                                "ControlMaster=auto",
                                "-o",
                                &format!("ControlPath={}", ctl.display()),
                                "-o",
                                "ControlPersist=60",
                            ]);
                        }
                        let ssh_url = format!("ssh://{ssh_target}");
                        cmd.arg("--").arg(&ssh_url).arg(&rcmd);
                        #[cfg(windows)]
                        cmd.creation_flags(0x0800_0000);
                        crate::ssh::run_ssh_command_streaming(cmd, on_chunk, cancel_rx).await
                    }
                }
            };

            let mut final_res = run_one(unix_cmd, cancel_rx).await;

            // If remote host is Windows (`sh` not recognized), automatically retry with PowerShell.
            if let Ok(code) = final_res {
                if code != 0 {
                    let looks_windows = this
                        .server_install_tasks
                        .lock()
                        .ok()
                        .and_then(|m| m.get(&task_id).map(|s| s.log.to_ascii_lowercase()))
                        .is_some_and(|l| {
                            l.contains("'sh' is not recognized")
                                || l.contains("the term 'sh' is not recognized")
                        });
                    if looks_windows {
                        if let Ok(mut map) = this.server_install_tasks.lock() {
                            if let Some(entry) = map.get_mut(&task_id) {
                                entry.log.push_str(
                                    "\n[Retty] Detected Windows remote host — running PowerShell installer...\n",
                                );
                            }
                        }
                        this.notify_ui();
                        let (cancel_tx2, cancel_rx2) = tokio::sync::oneshot::channel();
                        if let Ok(mut cancels) = this.server_install_cancel.lock() {
                            cancels.insert(task_id, cancel_tx2);
                        }
                        final_res = run_one(win_cmd, cancel_rx2).await;
                    }
                }
            }

            if let Ok(mut cancels) = this.server_install_cancel.lock() {
                cancels.remove(&task_id);
            }

            let mut should_reconnect = false;
            if let Ok(mut map) = this.server_install_tasks.lock() {
                if let Some(entry) = map.get_mut(&task_id) {
                    entry.running = false;
                    match final_res {
                        Ok(0) => {
                            entry.succeeded = Some(true);
                            entry.exit_code = Some(0);
                            if !entry.log.ends_with('\n') {
                                entry.log.push('\n');
                            }
                            entry.log.push_str(
                                "\n[Retty] Installation completed. Reconnecting to host...\n",
                            );
                            should_reconnect = true;
                        }
                        Ok(code) => {
                            entry.succeeded = Some(false);
                            entry.exit_code = Some(code);
                            if !entry.log.ends_with('\n') {
                                entry.log.push('\n');
                            }
                            entry.log.push_str(&format!(
                                "\n[Retty] Installer exited with code {code}.\n"
                            ));
                        }
                        Err(err) => {
                            entry.succeeded = Some(false);
                            entry.exit_code = None;
                            if !entry.log.ends_with('\n') {
                                entry.log.push('\n');
                            }
                            entry.log.push_str(&format!("\n[Retty] {err:#}\n"));
                        }
                    }
                }
            }
            this.notify_ui();

            if should_reconnect {
                this.send(HostCommand::Reconnect {
                    host_id: host_id_owned,
                });
            }
        });

        Ok(task_id)
    }

    /// Synchronously insert a new host into the visible snapshot list (if no host with
    /// the same protocol and address already exists) before the async `HostCommand::AddHost`
    /// spawns its connection loop. Prevents immediate UI/iCloud refreshes from adding duplicates.
    pub fn add_host_snapshot_now(&self, config: HostConfig) -> bool {
        let key = config.dedupe_key();
        let is_local_hc = config.is_local_herdr_core();
        let mut added = false;
        if let Ok(mut snaps) = self.snapshots.write() {
            let dup = snaps.iter().any(|h| {
                h.config.id == config.id || (!config.allow_duplicate && h.config.dedupe_key() == key)
            });
            if !dup {
                if is_local_hc {
                    let idx = snaps
                        .iter()
                        .position(|h| h.config.is_local_rex())
                        .map(|i| i + 1)
                        .unwrap_or(0);
                    snaps.insert(idx, HostSnapshot::new(config));
                } else {
                    snaps.push(HostSnapshot::new(config));
                }
                added = true;
            }
        }
        if added {
            self.notify_ui();
        }
        added
    }

    /// Synchronously drop a host from the visible snapshot list before the async
    /// `HostCommand::RemoveHost` tears down its background connection tasks.
    /// Prevents immediate UI/iCloud refreshes from observing a stale removed host.
    pub fn remove_host_snapshot_now(&self, host_id: &str) {
        let mut removed_urls: Vec<String> = Vec::new();
        if let Ok(mut snaps) = self.snapshots.write() {
            if let Some(h) = snaps.iter().find(|h| h.config.id == host_id) {
                removed_urls.push(h.config.transport_url());
                if let Some(bu) = h.config.backup_transport_url() {
                    removed_urls.push(bu);
                }
            }
            snaps.retain(|h| h.config.id != host_id);
        }
        if let Ok(mut cache) = self.metrics_cache.lock() {
            cache.remove(host_id);
        }
        if let Ok(mut ticks) = self.metrics_prev_ticks.lock() {
            ticks.remove(host_id);
        }
        for url in removed_urls {
            crate::ssh::clear_host_auth(&url);
            crate::ssh::clear_ssh_control_sockets(&url);
        }
        self.notify_ui();
    }

    pub fn take_worktree_op(&self, request_id: u64) -> Option<WorktreeOpResult> {
        let mut slot = self.last_worktree_op.lock().ok()?;
        if slot.as_ref().is_some_and(|r| r.request_id == request_id) {
            slot.take()
        } else {
            None
        }
    }

    fn set_worktree_op(&self, res: WorktreeOpResult) {
        if let Ok(mut slot) = self.last_worktree_op.lock() {
            *slot = Some(res);
        }
        self.notify_ui();
    }

    /// Schedule a deduplicated, TTL-cached background `git worktree list --porcelain` probe
    /// for `(host_id, raw_cwd)`. Works for both local hosts and SSH remote hosts.
    pub fn schedule_git_probe(&self, host_id: &str, raw_cwd: &str, force: bool) {
        let trimmed = raw_cwd.trim();
        if trimmed.is_empty() {
            return;
        }
        let norm_cwd = normalize_path_key(trimmed);
        if norm_cwd.is_empty() {
            return;
        }
        let (target, use_herdr_api) = {
            let snaps = match self.snapshots.read() {
                Ok(s) => s,
                Err(_) => return,
            };
            let Some(host) = snaps.iter().find(|h| h.config.id == host_id) else {
                return;
            };
            let rex_anchor = host
                .blocks
                .iter()
                .find(|(_, m)| {
                    m.pwd
                        .as_deref()
                        .and_then(normalize_pwd_path)
                        .is_some_and(|p| normalize_path_key(&p) == norm_cwd)
                        && !m.session_id.is_empty()
                })
                .or_else(|| host.blocks.iter().find(|(_, m)| !m.session_id.is_empty()))
                .map(|(bid, m)| (m.session_id.clone(), bid.clone()));
            let t = HostGitTarget::from_host_with_rex_anchor(&host.config, &host.active_url, rex_anchor);
            let herdr_fb = matches!(t, HostGitTarget::Unsupported)
                && host.config.backend == HostBackend::HerdrCore;
            (t, herdr_fb)
        };
        if matches!(target, HostGitTarget::Unsupported) && !use_herdr_api {
            return;
        }
        let ttl = match target {
            HostGitTarget::Local => Duration::from_secs(15),
            HostGitTarget::Ssh { .. } | HostGitTarget::RexApi { .. } => Duration::from_secs(120),
            HostGitTarget::Unsupported => Duration::from_secs(120),
        };

        let cache_key = (host_id.to_string(), norm_cwd.clone());
        {
            let Ok(mut map) = self.git_probes.lock() else {
                return;
            };
            let now = std::time::Instant::now();
            if let Some(entry) = map.get_mut(&cache_key) {
                if entry.in_flight || (!force && now.saturating_duration_since(entry.checked_at) < ttl) {
                    return;
                }
                entry.in_flight = true;
                entry.checked_at = now;
            } else {
                map.insert(
                    cache_key.clone(),
                    GitProbeEntry {
                        checked_at: now,
                        in_flight: true,
                    },
                );
            }
        }

        let snapshots = self.snapshots.clone();
        let probes = self.git_probes.clone();
        let probe_sem = self.git_probe_sem.clone();
        let rex_fs = self.rex_fs.clone();
        let running_hosts = self.running_hosts.clone();
        let notify = self.ui_notify_tx.clone();
        let hid = host_id.to_string();
        let cwd_owned = trimmed.to_string();
        let is_remote_probe = !matches!(target, HostGitTarget::Local);
        self.rt.spawn(async move {
            let _permit = if is_remote_probe {
                probe_sem.acquire_owned().await.ok()
            } else {
                None
            };
            let result = if use_herdr_api {
                let hc_rt = {
                    let g = running_hosts.lock().await;
                    g.get(&hid).and_then(|rh| match &rh.driver {
                        HostDriver::Herdr(rt) => Some(rt.clone()),
                        _ => None,
                    })
                };
                let hc_client = if let Some(rt) = hc_rt {
                    rt.client.lock().await.clone()
                } else {
                    None
                };
                if let Some(client) = hc_client {
                    list_worktrees_via_herdr_client(&client, &cwd_owned).await
                } else {
                    Ok(None)
                }
            } else {
                list_worktrees_with_rex_pool(&target, &cwd_owned, Some((&rex_fs, &hid))).await
            };
            if let Ok(mut map) = probes.lock() {
                if let Some(entry) = map.get_mut(&cache_key) {
                    entry.in_flight = false;
                    entry.checked_at = std::time::Instant::now();
                }
            }
            if let Ok(maybe_repo) = result {
                let mut changed = false;
                if let Ok(mut snaps) = snapshots.write() {
                    if let Some(host) = snaps.iter_mut().find(|h| h.config.id == hid) {
                        match maybe_repo {
                            Some(repo) => {
                                let repo_key = normalize_path_key(&repo.repo_root);
                                let wt_keys: Vec<String> = repo
                                    .worktrees
                                    .iter()
                                    .map(|w| normalize_path_key(&w.path))
                                    .collect();
                                if host.git_repos.get(&repo_key) != Some(&repo) {
                                    host.git_repos.insert(repo_key.clone(), repo);
                                    changed = true;
                                }
                                if host.cwd_to_repo.get(&norm_cwd) != Some(&Some(repo_key.clone())) {
                                    host.cwd_to_repo.insert(norm_cwd.clone(), Some(repo_key.clone()));
                                    changed = true;
                                }
                                for wk in wt_keys {
                                    host.cwd_to_repo.insert(wk, Some(repo_key.clone()));
                                }
                            }
                            None => {
                                if host.cwd_to_repo.get(&norm_cwd) != Some(&None) {
                                    host.cwd_to_repo.insert(norm_cwd.clone(), None);
                                    changed = true;
                                }
                            }
                        }
                    }
                }
                if changed {
                    let _ = notify.try_send(());
                }
            }
        });
    }

    pub fn discovered_remotes(&self) -> Vec<DiscoveredRemote> {
        self.discovered.read().map(|d| d.clone()).unwrap_or_default()
    }

    pub fn is_discovering(&self) -> bool {
        self.discovering.read().map(|b| *b).unwrap_or(false)
    }

    pub fn current_theme_spec(&self) -> TerminalThemeSpec {
        self.default_theme
            .read()
            .map(|t| *t)
            .unwrap_or_else(|_| crate::theme::Theme::REX_DARK.terminal_spec())
    }

    pub fn send(&self, cmd: HostCommand) {
        let _ = self.cmd_tx.send(cmd);
    }

    /// Apply a new terminal theme locally (`libghostty-vt`) AND notify all running terminal
    /// processes on Rex (`com.superlogical.terminal.set_theme`) and `herdr-core` (`FRAME_FACTS`).
    pub fn set_terminal_theme(&self, spec: TerminalThemeSpec) {
        if let Ok(mut c) = self.default_theme.write() {
            *c = spec;
        }
        if let Ok(terms) = self.terminals.lock() {
            for rt in terms.values() {
                if let Ok(mut vt) = rt.state.vt.lock() {
                    vt.set_default_colors(spec.fg, spec.bg, spec.cursor);
                }
                rt.state.rerender();
            }
        }
        self.send(HostCommand::ApplyTerminalTheme { theme: spec });
        self.notify_ui();
    }

    /// Return (or lazily start) the live `libghostty-vt` stream for `(host_id, session_id, block_id)`.
    pub fn ensure_terminal(&self, host_id: &str, session_id: &str, block_id: &str) -> Arc<LiveTerminalState> {
        let key = (host_id.to_string(), block_id.to_string());
        if let Ok(map) = self.terminals.lock() {
            if let Some(existing) = map.get(&key) {
                return existing.state.clone();
            }
        }

        let spec = self.current_theme_spec();
        let colors = (spec.fg, spec.bg, spec.cursor);
        let state = LiveTerminalState::new(100, 32, colors.0, colors.1, colors.2);
        let (cancel_tx, cancel_rx) = watch::channel(false);

        if let Ok(mut map) = self.terminals.lock() {
            if let Some(existing) = map.get(&key) {
                return existing.state.clone();
            }
            map.insert(key.clone(), RunningTerminal { state: state.clone(), cancel: cancel_tx });
        }

        // Forward terminal frame notifications to the dedicated per-terminal channel so active
        // panes repaint directly without triggering `WorkspaceView::refresh_from_backend()`.
        let mut dirty_rx = state.dirty.subscribe();
        let term_dirty_tx = self.term_dirty_tx.clone();
        let dirty_key = key.clone();
        let mut cancel_notify = cancel_rx.clone();
        self.rt.spawn(async move {
            loop {
                tokio::select! {
                    res = dirty_rx.changed() => {
                        if res.is_err() { break; }
                        let _ = term_dirty_tx.try_send(dirty_key.clone());
                    }
                    _ = cancel_notify.changed() => break,
                }
            }
        });

        // Spawn the Rex or herdr-core data stream task
        let host_id_s = host_id.to_string();
        let sid_s = session_id.to_string();
        let bid_s = block_id.to_string();
        let host_snap = self
            .snapshots()
            .into_iter()
            .find(|h| h.config.id == host_id_s);
        let backend_kind = host_snap
            .as_ref()
            .map(|h| h.config.backend)
            .unwrap_or(HostBackend::Rex);
        let base_url = host_snap
            .map(|h| h.active_url)
            .unwrap_or_else(|| "local://".to_string());
        let running_hosts = self.running_hosts.clone();
        let st_clone = state.clone();
        let theme_slot = self.default_theme.clone();

        if backend_kind == HostBackend::HerdrCore {
            self.rt.spawn(async move {
                run_herdr_terminal_stream(
                    running_hosts,
                    host_id_s,
                    bid_s,
                    st_clone,
                    theme_slot,
                    cancel_rx,
                )
                .await;
            });
            return state;
        }

        self.rt.spawn(async move {
            run_block_stream(
                base_url,
                st_clone,
                theme_slot,
                move || {
                    let rh = running_hosts.clone();
                    let hid = host_id_s.clone();
                    let sid = sid_s.clone();
                    let bid = bid_s.clone();
                    async move {
                        let client = {
                            let guard = rh.lock().await;
                            let entry = guard.get(&hid).ok_or_else(|| anyhow::anyhow!("unknown host"))?;
                            let HostDriver::Rex(slot) = &entry.driver else {
                                return Err(anyhow::anyhow!("not a rex host"));
                            };
                            let c = slot.lock().await.clone();
                            c.ok_or_else(|| anyhow::anyhow!("host offline"))?
                        };
                        let res: TicketResult = client
                            .call_as(
                                "data.connect",
                                Some(json!({
                                    "session_id": sid,
                                    "block_id": bid,
                                    "data_ref_id": "terminal",
                                    "subprotocol": TERMINAL_SUBPROTOCOL,
                                })),
                            )
                            .await?;
                        Ok(res.ticket)
                    }
                },
                cancel_rx,
            )
            .await;
        });

        state
    }

    pub fn drop_terminal(&self, host_id: &str, block_id: &str) {
        let key = (host_id.to_string(), block_id.to_string());
        if let Ok(mut map) = self.terminals.lock() {
            if let Some(rt) = map.remove(&key) {
                let _ = rt.cancel.send(true);
            }
        }
    }

    /// Fetch raw image bytes (local file, HTTP(S) URL, remote `herdr-core` via `machine.exec`,
    /// or remote SSH Rex) on the Tokio runtime so GPUI callers can await safely without a Tokio reactor.
    pub fn fetch_image_preview(
        self: &Arc<Self>,
        host_id: String,
        source: crate::image_preview::ImagePreviewSource,
        proxy: Option<String>,
        ignore_tls: bool,
    ) -> async_channel::Receiver<anyhow::Result<(Vec<u8>, String)>> {
        let (tx, rx) = async_channel::bounded(1);
        let b = self.clone();
        self.rt.spawn(async move {
            let res = async {
                let source = match source {
                    crate::image_preview::ImagePreviewSource::FilePath { raw_path, .. }
                        if crate::image_preview::extract_http_url(&raw_path).is_some() =>
                    {
                        crate::image_preview::ImagePreviewSource::Url(
                            crate::image_preview::extract_http_url(&raw_path).unwrap(),
                        )
                    }
                    other => other,
                };
                match source {
                    crate::image_preview::ImagePreviewSource::Url(url) => {
                        let bytes = crate::image_preview::fetch_image_url(
                            &url,
                            proxy.as_deref(),
                            ignore_tls,
                        )
                        .await?;
                        Ok((bytes, url))
                    }
                    crate::image_preview::ImagePreviewSource::FilePath { raw_path, cwd } => {
                        let resolved =
                            crate::image_preview::resolve_path_against_cwd(&raw_path, cwd.as_deref());
                        let snap = b
                            .snapshots()
                            .into_iter()
                            .find(|h| h.config.id == host_id);
                        let Some(snap) = snap else {
                            return Err(anyhow::anyhow!("Host not found"));
                        };
                        async fn fetch_rex_image_bytes(
                            rex_fs: &crate::rex::fs::RexFsPool,
                            host_id: &str,
                            base_url: &str,
                            sid: &str,
                            bid: &str,
                            resolved: &str,
                        ) -> anyhow::Result<Vec<u8>> {
                            let (total_size, truncated, data) = rex_fs
                                .download_file(
                                    host_id,
                                    base_url,
                                    sid,
                                    bid,
                                    resolved,
                                    crate::image_preview::MAX_PREVIEW_BYTES,
                                    false,
                                    None,
                                )
                                .await
                                .map_err(crate::image_preview::normalize_remote_fs_error)?;
                            if truncated || total_size > crate::image_preview::MAX_PREVIEW_BYTES as u64 {
                                return Err(anyhow::anyhow!(
                                    "Remote image exceeds 25 MB preview limit ({})",
                                    crate::image_preview::format_byte_size(total_size as usize)
                                ));
                            }
                            Ok(data)
                        }
                        let bytes = if snap.config.url.starts_with("local://") {
                            crate::image_preview::fetch_local_image(&resolved).await?
                        } else if snap.config.backend == HostBackend::HerdrCore {
                            let rt = b
                                .herdr_for(&host_id)
                                .await
                                .ok_or_else(|| anyhow::anyhow!("herdr-core host is offline"))?;
                            let client = rt
                                .client
                                .lock()
                                .await
                                .clone()
                                .ok_or_else(|| anyhow::anyhow!("herdr-core host is offline"))?;
                            crate::image_preview::fetch_remote_image_via_herdr(&client, &resolved)
                                .await?
                        } else if let Some((base_url, sid, bid, true)) = b.rex_fs_anchor(&host_id) {
                            fetch_rex_image_bytes(&b.rex_fs, &host_id, &base_url, &sid, &bid, &resolved)
                                .await?
                        } else if let Some(ssh_target) =
                            snap.active_transport_url().strip_prefix("ssh://")
                        {
                            match crate::image_preview::fetch_remote_image_via_ssh(
                                ssh_target, &resolved,
                            )
                            .await
                            {
                                Ok(data) => data,
                                Err(ssh_err) => {
                                    if !crate::image_preview::is_terminal_image_error(&ssh_err) {
                                        if let Some((base_url, sid, bid, _)) =
                                            b.rex_fs_anchor(&host_id)
                                        {
                                            if let Ok(data) = fetch_rex_image_bytes(
                                                &b.rex_fs, &host_id, &base_url, &sid, &bid, &resolved,
                                            )
                                            .await
                                            {
                                                return Ok((data, resolved));
                                            }
                                        }
                                    }
                                    return Err(ssh_err);
                                }
                            }
                        } else if let Some((base_url, sid, bid, _)) = b.rex_fs_anchor(&host_id) {
                            fetch_rex_image_bytes(&b.rex_fs, &host_id, &base_url, &sid, &bid, &resolved)
                                .await?
                        } else {
                            return Err(anyhow::anyhow!(
                                "Remote file preview requires SSH, Rex WebSocket, or herdr-core transport"
                            ));
                        };
                        Ok((bytes, resolved))
                    }
                }
            }
            .await;
            let _ = tx.send(res).await;
        });
        rx
    }

    /// Returns `(base_url, session_id, block_id, is_direct_ws)` for an online Rex host so
    /// callers can invoke Rex API rev-13 `list_dir` / `download_begin` over WebSocket.
    /// `is_direct_ws` is true for `ws://`, `wss://`, `http://`, and `https://` (e.g. Tailscale).
    pub fn rex_fs_anchor(&self, host_id: &str) -> Option<(String, String, String, bool)> {
        let snap = self
            .snapshots()
            .into_iter()
            .find(|h| h.config.id == host_id)?;
        if snap.config.backend != HostBackend::Rex {
            return None;
        }
        let base_url = if !snap.active_url.trim().is_empty() {
            snap.active_url.clone()
        } else {
            snap.config.transport_url()
        };
        let is_direct_ws = base_url.starts_with("ws://")
            || base_url.starts_with("wss://")
            || base_url.starts_with("http://")
            || base_url.starts_with("https://");
        let (sid, bid) = snap
            .blocks
            .iter()
            .find(|(_, m)| !m.session_id.is_empty() && !m.exited)
            .or_else(|| snap.blocks.iter().find(|(_, m)| !m.session_id.is_empty()))
            .map(|(bid, m)| (m.session_id.clone(), bid.clone()))?;
        Some((base_url, sid, bid, is_direct_ws))
    }

    /// Returns true if `host_id` refers to the local machine (`local://` or `unix://`).
    pub fn is_local_host(&self, host_id: &str) -> bool {
        self.snapshots()
            .into_iter()
            .find(|h| h.config.id == host_id)
            .is_some_and(|snap| {
                snap.active_url.starts_with("local://")
                    || snap.active_url.starts_with("unix://")
                    || snap.config.url.starts_with("local://")
            })
    }

    /// Best-known operating system of `host_id` (local or remote).
    pub fn host_remote_os(&self, host_id: &str) -> crate::shells::RemoteOs {
        let Some(snap) = self
            .snapshots()
            .into_iter()
            .find(|h| h.config.id == host_id)
        else {
            return crate::shells::RemoteOs::Unknown;
        };
        if snap.active_url.starts_with("local://")
            || snap.active_url.starts_with("unix://")
            || snap.config.url.starts_with("local://")
        {
            return if cfg!(target_os = "windows") {
                crate::shells::RemoteOs::Windows
            } else if cfg!(target_os = "macos") {
                crate::shells::RemoteOs::MacOs
            } else {
                crate::shells::RemoteOs::Linux
            };
        }
        if snap.shell_catalog.os != crate::shells::RemoteOs::Unknown {
            return snap.shell_catalog.os;
        }
        // Heuristic fallback from any reported Windows drive-letter CWD in live blocks
        for meta in snap.blocks.values() {
            if let Some(ref pwd) = meta.pwd {
                let b = pwd.as_bytes();
                if b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/') {
                    return crate::shells::RemoteOs::Windows;
                }
            }
        }
        crate::shells::RemoteOs::Unknown
    }

    /// Execute a read-only PowerShell script on a Windows host (`local://`, `herdr-core`
    /// `machine.exec`, or `ssh://`) using UTF-16LE `-EncodedCommand` so arbitrary quotes,
    /// paths, and UTF-8 JSON survive `cmd.exe`/OpenSSH untouched.
    pub(crate) fn encode_powershell_utf16le_base64(script: &str) -> String {
        use base64::Engine as _;
        let utf16_bytes: Vec<u8> = script
            .encode_utf16()
            .flat_map(|u| u.to_le_bytes())
            .collect();
        base64::engine::general_purpose::STANDARD.encode(&utf16_bytes)
    }

    fn gzip_base64(input: &[u8]) -> String {
        use base64::Engine as _;
        use flate2::{write::GzEncoder, Compression};
        use std::io::Write as _;

        let mut encoder = GzEncoder::new(Vec::new(), Compression::best());
        let _ = encoder.write_all(input);
        let compressed = encoder.finish().unwrap_or_default();
        base64::engine::general_purpose::STANDARD.encode(compressed)
    }

    pub(crate) fn build_unix_ssh_remote_command(
        unix_script: &str,
        args: &[&str],
        compress: bool,
    ) -> String {
        let posix_quote = |s: &str| format!("'{}'", s.replace('\'', "'\"'\"'"));
        let mut remote_cmd = if compress {
            let gz_b64 = Self::gzip_base64(unix_script.as_bytes());
            format!(
                "sh -c 'B=$1; shift; (printf %s \"$B\" | base64 -d 2>/dev/null || printf %s \"$B\" | base64 -D) | gzip -dc | sh -s -- \"$@\"' _ {}",
                posix_quote(&gz_b64)
            )
        } else {
            format!("sh -c {} _", posix_quote(unix_script))
        };
        for a in args {
            remote_cmd.push(' ');
            remote_cmd.push_str(&posix_quote(a));
        }
        remote_cmd
    }

    pub(crate) fn build_windows_ps_ssh_command(ps_script: &str) -> String {
        let encoded = Self::encode_powershell_utf16le_base64(ps_script);
        if encoded.len() <= 7_000 {
            format!(
                "powershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass -EncodedCommand {encoded}"
            )
        } else {
            let gz_b64 = Self::gzip_base64(ps_script.as_bytes());
            format!(
                "powershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass -Command \"Invoke-Expression (New-Object IO.StreamReader((New-Object IO.Compression.GzipStream((New-Object IO.MemoryStream(,[Convert]::FromBase64String('{gz_b64}'))),[IO.Compression.CompressionMode]::Decompress)),[Text.Encoding]::UTF8)).ReadToEnd()\""
            )
        }
    }

    #[cfg(all(
        not(any(target_os = "ios", target_os = "android")),
        not(feature = "mobile-ssh")
    ))]
    async fn run_command_with_stdin_timeout(
        mut cmd: tokio::process::Command,
        stdin_bytes: Vec<u8>,
        timeout_secs: u64,
        max_bytes: usize,
        timeout_msg: &'static str,
    ) -> anyhow::Result<(i32, Vec<u8>)> {
        use tokio::io::AsyncWriteExt as _;

        cmd.stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        let mut child = cmd.spawn()?;
        let mut stdin = child.stdin.take();

        let run = async {
            let write_fut = async move {
                if let Some(mut s) = stdin.take() {
                    let _ = s.write_all(&stdin_bytes).await;
                    let _ = s.shutdown().await;
                }
            };
            let wait_fut = child.wait_with_output();
            let ((), output_res) = tokio::join!(write_fut, wait_fut);
            output_res
        };

        let out = tokio::time::timeout(Duration::from_secs(timeout_secs.max(2)), run)
            .await
            .map_err(|_| anyhow::anyhow!(timeout_msg))??;
        let code = out.status.code().unwrap_or(-1);
        let mut stdout = out.stdout;
        if stdout.len() > max_bytes {
            stdout.truncate(max_bytes);
        }
        Ok((code, stdout))
    }

    pub async fn exec_host_powershell(
        self: &Arc<Self>,
        host_id: &str,
        ps_script: &str,
        timeout_secs: u64,
        max_bytes: usize,
    ) -> anyhow::Result<(i32, Vec<u8>)> {
        #[cfg(all(windows, not(feature = "mobile-ssh")))]
        const PS_STDIN_BOOTSTRAP: &str = "$b=[Console]::In.ReadLine(); if($b){ Invoke-Expression ([Text.Encoding]::Unicode.GetString([Convert]::FromBase64String($b.Trim()))) }";

        let snap = self
            .snapshots()
            .into_iter()
            .find(|h| h.config.id == host_id)
            .ok_or_else(|| anyhow::anyhow!("Host not found"))?;

        let encoded = Self::encode_powershell_utf16le_base64(ps_script);

        let is_local = snap.active_url.starts_with("local://")
            || snap.active_url.starts_with("unix://")
            || snap.config.url.starts_with("local://");

        if is_local {
            #[cfg(all(windows, not(feature = "mobile-ssh")))]
            {
                let bootstrap_b64 = Self::encode_powershell_utf16le_base64(PS_STDIN_BOOTSTRAP);
                let payload_stdin = format!("{encoded}\n").into_bytes();
                let mut cmd = tokio::process::Command::new("powershell.exe");
                cmd.args([
                    "-NoProfile",
                    "-NonInteractive",
                    "-ExecutionPolicy",
                    "Bypass",
                    "-EncodedCommand",
                    &bootstrap_b64,
                ])
                .creation_flags(0x0800_0000);
                return Self::run_command_with_stdin_timeout(
                    cmd,
                    payload_stdin,
                    timeout_secs,
                    max_bytes,
                    "Local PowerShell command timed out",
                )
                .await;
            }
            #[cfg(all(windows, feature = "mobile-ssh"))]
            {
                let mut cmd = tokio::process::Command::new("powershell.exe");
                cmd.args([
                    "-NoProfile",
                    "-NonInteractive",
                    "-ExecutionPolicy",
                    "Bypass",
                    "-EncodedCommand",
                    &encoded,
                ])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .creation_flags(0x0800_0000);
                let out = tokio::time::timeout(
                    Duration::from_secs(timeout_secs.max(2)),
                    cmd.output(),
                )
                .await
                .map_err(|_| anyhow::anyhow!("Local PowerShell command timed out"))??;
                let code = out.status.code().unwrap_or(-1);
                let mut stdout = out.stdout;
                if stdout.len() > max_bytes {
                    stdout.truncate(max_bytes);
                }
                return Ok((code, stdout));
            }
            #[cfg(not(windows))]
            {
                return Err(anyhow::anyhow!(
                    "Local PowerShell execution is only available on Windows"
                ));
            }
        }

        if snap.config.backend == HostBackend::HerdrCore {
            let rt = self
                .herdr_for(host_id)
                .await
                .ok_or_else(|| anyhow::anyhow!("herdr-core host is offline"))?;
            let client = rt
                .client
                .lock()
                .await
                .clone()
                .ok_or_else(|| anyhow::anyhow!("herdr-core host is offline"))?;
            let argv = [
                "powershell.exe",
                "-NoProfile",
                "-NonInteractive",
                "-ExecutionPolicy",
                "Bypass",
                "-EncodedCommand",
                encoded.as_str(),
            ];
            let (code, mut stdout) = client.exec_command(&argv, timeout_secs.max(2)).await?;
            if stdout.len() > max_bytes {
                stdout.truncate(max_bytes);
            }
            return Ok((code, stdout));
        }

        if let Some(ssh_target_raw) = snap.active_transport_url().strip_prefix("ssh://") {
            let remote_cmd = Self::build_windows_ps_ssh_command(ps_script);

            #[cfg(feature = "mobile-ssh")]
            {
                let (code, stdout, _stderr) = tokio::time::timeout(
                    Duration::from_secs(timeout_secs.max(2)),
                    crate::ssh_russh::exec_output_with_status(
                        ssh_target_raw,
                        &remote_cmd,
                        max_bytes,
                    ),
                )
                .await
                .map_err(|_| anyhow::anyhow!("Remote Windows SSH command timed out"))??;
                return Ok((code.unwrap_or(0) as i32, stdout));
            }

            #[cfg(not(feature = "mobile-ssh"))]
            {
                let (ssh_target, jump_host) =
                    crate::config::split_ssh_authority_and_jump(ssh_target_raw);
                let mut cmd = tokio::process::Command::new("ssh");
                cmd.arg("-T")
                    .arg("-o")
                    .arg("ConnectTimeout=6")
                    .arg("-o")
                    .arg("ClearAllForwardings=yes");
                crate::ssh::configure_ssh_auth(&mut cmd, ssh_target_raw);
                if let Some(jump) = jump_host {
                    if let Ok(Some(j)) = crate::config::normalize_jump_host(jump) {
                        cmd.arg("-J").arg(j);
                    }
                }
                #[cfg(unix)]
                if let Some(ctl) = crate::rex::transport::ssh_control_path(ssh_target_raw) {
                    cmd.args([
                        "-o",
                        "ControlMaster=auto",
                        "-o",
                        &format!("ControlPath={}", ctl.display()),
                        "-o",
                        "ControlPersist=60",
                    ]);
                }
                let ssh_url = format!("ssh://{ssh_target}");
                cmd.arg("--").arg(&ssh_url).arg(&remote_cmd);
                #[cfg(windows)]
                cmd.creation_flags(0x0800_0000);
                let out = crate::ssh::run_ssh_command_output(
                    cmd,
                    Duration::from_secs(timeout_secs.max(2)),
                    "Remote Windows SSH command timed out",
                )
                .await?;
                let code = out.status.code().unwrap_or(-1);
                let mut stdout = out.stdout;
                if stdout.len() > max_bytes {
                    stdout.truncate(max_bytes);
                }
                return Ok((code, stdout));
            }
        }

        Err(anyhow::anyhow!(
            "Agent Chat requires SSH, herdr-core, or local host transport"
        ))
    }

    /// Execute a read-only POSIX shell script with positional arguments (`$1`, `$2`, ...)
    /// on the target host over whichever transport is active (`local://`, `herdr-core`
    /// `machine.exec`, or `ssh://` via `russh` / OpenSSH).
    pub async fn exec_host_shell(
        self: &Arc<Self>,
        host_id: &str,
        unix_script: &str,
        args: &[&str],
        timeout_secs: u64,
        max_bytes: usize,
    ) -> anyhow::Result<(i32, Vec<u8>)> {
        let snap = self
            .snapshots()
            .into_iter()
            .find(|h| h.config.id == host_id)
            .ok_or_else(|| anyhow::anyhow!("Host not found"))?;

        let is_local = snap.active_url.starts_with("local://")
            || snap.active_url.starts_with("unix://")
            || snap.config.url.starts_with("local://");

        if is_local {
            #[cfg(all(
                not(any(target_os = "ios", target_os = "android")),
                not(feature = "mobile-ssh")
            ))]
            {
                let mut cmd = tokio::process::Command::new("sh");
                cmd.arg("-s").arg("--");
                for a in args {
                    cmd.arg(a);
                }
                #[cfg(windows)]
                cmd.creation_flags(0x0800_0000);
                // Append POSIX `exit` so `sh -s --` terminates immediately (preserving `$?`)
                // even if Win32-OpenSSH or a pipe fails to forward stdin EOF.
                let mut stdin_bytes = unix_script.as_bytes().to_vec();
                if !stdin_bytes.ends_with(b"\n") {
                    stdin_bytes.push(b'\n');
                }
                stdin_bytes.extend_from_slice(b"exit\n");
                return Self::run_command_with_stdin_timeout(
                    cmd,
                    stdin_bytes,
                    timeout_secs,
                    max_bytes,
                    "Local host command timed out",
                )
                .await;
            }
            #[cfg(all(
                not(any(target_os = "ios", target_os = "android")),
                feature = "mobile-ssh"
            ))]
            {
                let mut cmd = tokio::process::Command::new("sh");
                cmd.arg("-c").arg(unix_script).arg("_");
                for a in args {
                    cmd.arg(a);
                }
                cmd.stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::piped())
                    .stderr(std::process::Stdio::piped());
                #[cfg(windows)]
                cmd.creation_flags(0x0800_0000);
                let out = tokio::time::timeout(
                    Duration::from_secs(timeout_secs.max(2)),
                    cmd.output(),
                )
                .await
                .map_err(|_| anyhow::anyhow!("Local host command timed out"))??;
                let code = out.status.code().unwrap_or(-1);
                let mut stdout = out.stdout;
                if stdout.len() > max_bytes {
                    stdout.truncate(max_bytes);
                }
                return Ok((code, stdout));
            }
            #[cfg(any(target_os = "ios", target_os = "android"))]
            {
                return Err(anyhow::anyhow!(
                    "Local shell execution is unavailable on mobile"
                ));
            }
        }

        if snap.config.backend == HostBackend::HerdrCore {
            let rt = self
                .herdr_for(host_id)
                .await
                .ok_or_else(|| anyhow::anyhow!("herdr-core host is offline"))?;
            let client = rt
                .client
                .lock()
                .await
                .clone()
                .ok_or_else(|| anyhow::anyhow!("herdr-core host is offline"))?;
            let mut argv: Vec<&str> = Vec::with_capacity(4 + args.len());
            argv.push("sh");
            argv.push("-c");
            argv.push(unix_script);
            argv.push("_");
            argv.extend_from_slice(args);
            let (code, mut stdout) = client.exec_command(&argv, timeout_secs.max(2)).await?;
            if stdout.len() > max_bytes {
                stdout.truncate(max_bytes);
            }
            return Ok((code, stdout));
        }

        if let Some(ssh_target_raw) = snap.active_transport_url().strip_prefix("ssh://") {
            #[cfg(feature = "mobile-ssh")]
            {
                let remote_cmd = Self::build_unix_ssh_remote_command(unix_script, args, false);
                let (code, stdout, _stderr) = tokio::time::timeout(
                    Duration::from_secs(timeout_secs.max(2)),
                    crate::ssh_russh::exec_output_with_status(
                        ssh_target_raw,
                        &remote_cmd,
                        max_bytes,
                    ),
                )
                .await
                .map_err(|_| anyhow::anyhow!("Remote SSH command timed out"))??;
                return Ok((code.unwrap_or(0) as i32, stdout));
            }

            #[cfg(not(feature = "mobile-ssh"))]
            {
                let raw_cmd = Self::build_unix_ssh_remote_command(unix_script, args, false);
                // Compress large Unix scripts with gzip+base64 on Windows so `CreateProcessW`
                // stays well below its 32,767-char limit without piping stdin (which hangs on
                // Win32-OpenSSH 9.5p2).
                let remote_cmd = if cfg!(windows) && raw_cmd.len() > 24_000 {
                    Self::build_unix_ssh_remote_command(unix_script, args, true)
                } else {
                    raw_cmd
                };
                let (ssh_target, jump_host) =
                    crate::config::split_ssh_authority_and_jump(ssh_target_raw);
                let mut cmd = tokio::process::Command::new("ssh");
                cmd.arg("-T")
                    .arg("-o")
                    .arg("ConnectTimeout=6")
                    .arg("-o")
                    .arg("ClearAllForwardings=yes");
                crate::ssh::configure_ssh_auth(&mut cmd, ssh_target_raw);
                if let Some(jump) = jump_host {
                    if let Ok(Some(j)) = crate::config::normalize_jump_host(jump) {
                        cmd.arg("-J").arg(j);
                    }
                }
                #[cfg(unix)]
                if let Some(ctl) = crate::rex::transport::ssh_control_path(ssh_target_raw) {
                    cmd.args([
                        "-o",
                        "ControlMaster=auto",
                        "-o",
                        &format!("ControlPath={}", ctl.display()),
                        "-o",
                        "ControlPersist=60",
                    ]);
                }
                let ssh_url = format!("ssh://{ssh_target}");
                cmd.arg("--").arg(&ssh_url).arg(&remote_cmd);
                #[cfg(windows)]
                cmd.creation_flags(0x0800_0000);
                let out = crate::ssh::run_ssh_command_output(
                    cmd,
                    Duration::from_secs(timeout_secs.max(2)),
                    "Remote SSH command timed out",
                )
                .await?;
                let code = out.status.code().unwrap_or(-1);
                let mut stdout = out.stdout;
                if stdout.len() > max_bytes {
                    stdout.truncate(max_bytes);
                }
                return Ok((code, stdout));
            }
        }

        Err(anyhow::anyhow!(
            "Agent Chat requires SSH, herdr-core, or local host transport"
        ))
    }

    /// Discover Claude Code, Codex, and Antigravity (`agy`) transcript sessions on `host_id`
    /// ranked against the live pane metadata and VT screen fingerprints. Runs on `Backend`'s
    /// Tokio runtime so GPUI callers can await safely without a Tokio reactor.
    pub fn agent_chat_list_sessions(
        self: &Arc<Self>,
        host_id: String,
        block_id: String,
    ) -> async_channel::Receiver<anyhow::Result<Vec<crate::agent_chat::AgentSessionCandidate>>> {
        let (tx, rx) = async_channel::bounded(1);
        let b = self.clone();
        self.rt.spawn(async move {
            let res = async {
                let meta = b
                    .snapshots()
                    .into_iter()
                    .find(|h| h.config.id == host_id)
                    .and_then(|h| h.blocks.get(&block_id).cloned());
                let cwd = meta.as_ref().and_then(|m| m.pwd.clone());
                let title = meta.as_ref().map(|m| m.title.clone());
                let mut kind = crate::agent_chat::detect_pane_agent(meta.as_ref());
                let mut fingerprints = Vec::new();
                if let Some(term) = b.terminal_state(&host_id, &block_id) {
                    let plain = term.snapshot_frame().plain_text();
                    if kind == crate::agent_chat::AgentKind::Unknown {
                        kind = crate::agent_chat::detect_agent_from_screen(&plain);
                    }
                    fingerprints = crate::agent_chat::extract_screen_fingerprints(&plain);
                }
                let pane_pids = crate::agent_chat::extract_pane_agent_pids(meta.as_ref(), kind);
                crate::agent_chat::discover_host_sessions_for_pane(
                    &b,
                    &host_id,
                    cwd.as_deref(),
                    kind,
                    title.as_deref(),
                    &fingerprints,
                    &pane_pids,
                )
                .await
                .map(|r| r.candidates)
            }
            .await;
            let _ = tx.send(res).await;
        });
        rx
    }

    /// List relative workspace file paths inside the pane's current working directory
    /// for `@` file-mention autocomplete in Agent Chat.
    pub fn agent_chat_list_files(
        self: &Arc<Self>,
        host_id: String,
        block_id: String,
        cwd_hint: Option<String>,
    ) -> async_channel::Receiver<anyhow::Result<Vec<String>>> {
        let (tx, rx) = async_channel::bounded(1);
        let b = self.clone();
        self.rt.spawn(async move {
            let cwd = b
                .snapshots()
                .into_iter()
                .find(|h| h.config.id == host_id)
                .and_then(|h| h.blocks.get(&block_id).and_then(|m| m.pwd.clone()))
                .and_then(|raw| normalize_pwd_path(&raw))
                .or_else(|| {
                    b.terminal_state(&host_id, &block_id)
                        .and_then(|st| st.pwd())
                        .and_then(|raw| normalize_pwd_path(&raw))
                })
                .or_else(|| cwd_hint.as_deref().and_then(normalize_pwd_path));
            let res =
                crate::agent_chat::list_workspace_files(&b, &host_id, cwd.as_deref()).await;
            let _ = tx.send(res).await;
        });
        rx
    }

    /// Fetch (incrementally tailed) normalized Agent Chat snapshot for `(host_id, block_id)`,
    /// automatically enriching `live_tail_lines` from the live VT frame while `working`/`blocked`.
    #[allow(clippy::too_many_arguments)]
    pub fn agent_chat_fetch_snapshot(
        self: &Arc<Self>,
        cache: Arc<crate::agent_chat::TranscriptTailCache>,
        host_id: String,
        block_id: String,
        session_id: Option<String>,
        session_path: Option<String>,
        agent_kind: Option<crate::agent_chat::AgentKind>,
        force_reload: bool,
    ) -> async_channel::Receiver<anyhow::Result<crate::agent_chat::AgentConversationSnapshot>> {
        self.agent_chat_fetch_snapshot_with_options(
            cache,
            host_id,
            block_id,
            session_id,
            session_path,
            agent_kind,
            force_reload,
            false,
            false,
        )
    }

    /// Fetch Agent Chat snapshot with optional `load_earlier` history expansion and `user_selected` pinning.
    #[allow(clippy::too_many_arguments)]
    pub fn agent_chat_fetch_snapshot_with_options(
        self: &Arc<Self>,
        cache: Arc<crate::agent_chat::TranscriptTailCache>,
        host_id: String,
        block_id: String,
        session_id: Option<String>,
        session_path: Option<String>,
        agent_kind: Option<crate::agent_chat::AgentKind>,
        force_reload: bool,
        load_earlier: bool,
        user_selected: bool,
    ) -> async_channel::Receiver<anyhow::Result<crate::agent_chat::AgentConversationSnapshot>> {
        let (tx, rx) = async_channel::bounded(1);
        let b = self.clone();
        self.rt.spawn(async move {
            let res = async {
                let meta = b
                    .snapshots()
                    .into_iter()
                    .find(|h| h.config.id == host_id)
                    .and_then(|h| h.blocks.get(&block_id).cloned());
                let term_state = b.terminal_state(&host_id, &block_id);
                let term_pwd = term_state.as_ref().and_then(|t| t.pwd());
                let cwd = meta
                    .as_ref()
                    .and_then(|m| m.pwd.as_deref())
                    .and_then(normalize_pwd_path)
                    .or_else(|| term_pwd.as_deref().and_then(normalize_pwd_path));
                let title = meta.as_ref().map(|m| m.title.clone());
                let top_status = meta.as_ref().and_then(|m| m.top_status());
                let status_state = top_status.as_ref().map(|s| s.state.clone());
                let status_title = top_status.as_ref().and_then(|s| s.title.clone());
                let status_msg = top_status.as_ref().and_then(|s| s.msg.clone());
                let is_working = status_state.as_deref() == Some("working");
                let mut kind = agent_kind.unwrap_or_else(|| {
                    crate::agent_chat::detect_pane_agent(meta.as_ref())
                });
                let live_plain = term_state.map(|t| t.snapshot_frame().plain_text());
                if kind == crate::agent_chat::AgentKind::Unknown {
                    if let Some(ref plain) = live_plain {
                        kind = crate::agent_chat::detect_agent_from_screen(plain);
                    }
                }
                let pane_pids = crate::agent_chat::extract_pane_agent_pids(meta.as_ref(), kind);
                let binding_invalidated = cache.evaluate_pane_binding_invalidation(
                    &host_id,
                    &block_id,
                    &pane_pids,
                    cwd.as_deref(),
                    session_path.as_deref(),
                );
                let screen_state = live_plain
                    .as_deref()
                    .map(|p| crate::agent_chat::classify_live_agent_screen(p, kind))
                    .unwrap_or(crate::agent_chat::LiveScreenSessionState::Ongoing);
                let fingerprints = live_plain
                    .as_deref()
                    .map(crate::agent_chat::extract_screen_fingerprints)
                    .unwrap_or_default();

                #[cfg_attr(any(target_os = "ios", target_os = "android"), allow(unused_mut))]
                let mut local_exact_changed = false;
                #[cfg(not(any(target_os = "ios", target_os = "android")))]
                if !user_selected && b.is_local_host(&host_id) && !pane_pids.is_empty() {
                    if let Some(home) = dirs::home_dir() {
                        let live_sid = match kind {
                            crate::agent_chat::AgentKind::Claude => {
                                crate::agent_chat::resolve_local_claude_session_for_pids(
                                    &home, &pane_pids,
                                )
                                .map(|(sid, _)| sid)
                            }
                            crate::agent_chat::AgentKind::Agy => {
                                if cache.should_verify_binding_now(
                                    &host_id,
                                    &block_id,
                                    std::time::Duration::from_secs(3),
                                ) {
                                    cache.mark_binding_verified(&host_id, &block_id);
                                    crate::agent_chat::resolve_local_agy_session_for_pids(
                                        &pane_pids,
                                    )
                                } else {
                                    None
                                }
                            }
                            crate::agent_chat::AgentKind::Omp => {
                                if cache.should_verify_binding_now(
                                    &host_id,
                                    &block_id,
                                    std::time::Duration::from_secs(3),
                                ) {
                                    cache.mark_binding_verified(&host_id, &block_id);
                                    crate::agent_chat::resolve_local_omp_session_for_pids(
                                        &home, &pane_pids,
                                    )
                                    .map(|(sid, _)| sid)
                                } else {
                                    None
                                }
                            }
                            _ => None,
                        };
                        if let Some(live_sid) = live_sid {
                            if session_id.as_deref() != Some(live_sid.as_str()) {
                                local_exact_changed = true;
                            }
                        }
                    }
                }

                let drop_auto_binding = !user_selected
                    && (screen_state == crate::agent_chat::LiveScreenSessionState::FreshEmpty
                        || binding_invalidated
                        || local_exact_changed
                        || (force_reload && session_path.is_some()));
                let (effective_session_id, effective_session_path) = if drop_auto_binding {
                    (None, None)
                } else {
                    (session_id, session_path)
                };
                let did_discover = effective_session_path
                    .as_deref()
                    .is_none_or(|s| s.trim().is_empty());

                let mut available_sessions = Vec::new();
                let resolved: Option<(String, String, crate::agent_chat::AgentKind, String)> =
                    if let Some(p) = effective_session_path.filter(|s| !s.trim().is_empty()) {
                        Some((
                            p,
                            effective_session_id.unwrap_or_default(),
                            kind,
                            title.clone().unwrap_or_default(),
                        ))
                    } else {
                        let disc = crate::agent_chat::discover_host_sessions_for_pane(
                            &b,
                            &host_id,
                            cwd.as_deref(),
                            kind,
                            title.as_deref(),
                            &fingerprints,
                            &pane_pids,
                        )
                        .await?;
                        let picked = crate::agent_chat::select_best_session_candidate(
                            &disc.candidates,
                            kind,
                            cwd.as_deref(),
                            effective_session_id.as_deref(),
                            disc.exact_session_id.as_deref(),
                            screen_state,
                        );
                        let picked_owned = picked.cloned();
                        if !user_selected {
                            let exact_pid = disc.exact_session_id.is_some()
                                && picked_owned
                                    .as_ref()
                                    .is_some_and(|c| Some(c.id.as_str()) == disc.exact_session_id.as_deref());
                            cache.record_pane_auto_binding(
                                &host_id,
                                &block_id,
                                picked_owned.as_ref().map(|c| c.id.as_str()),
                                picked_owned.as_ref().map(|c| c.path.as_str()),
                                picked_owned.as_ref().and_then(|c| c.cwd.as_deref()),
                                &pane_pids,
                                cwd.as_deref(),
                                exact_pid,
                            );
                        }
                        available_sessions = disc.candidates;
                        picked_owned.map(|cand| {
                            let ft = if cand.title.trim().is_empty() {
                                title.clone().unwrap_or_default()
                            } else {
                                cand.title.clone()
                            };
                            (cand.path, cand.id, cand.agent, ft)
                        })
                    };

                let make_empty_snap = || crate::agent_chat::AgentConversationSnapshot {
                    session_id: String::new(),
                    session_path: String::new(),
                    agent: kind,
                    driver: crate::agent_chat::AgentChatDriverKind::TranscriptPty,
                    title: title.clone().unwrap_or_default(),
                    model: None,
                    cwd: cwd.clone(),
                    file_bytes: 0,
                    total_steps: 0,
                    turns: Vec::new(),
                    available_sessions: Vec::new(),
                    live_tail_lines: Vec::new(),
                    tasks: Vec::new(),
                    usage: None,
                    vt_screen_lines: Vec::new(),
                    pending_approval: None,
                    has_earlier_history: false,
                    earlier_bytes: 0,
                };

                let mut snap = if let Some((
                    resolved_path,
                    resolved_sid,
                    resolved_kind,
                    fallback_title,
                )) = resolved
                {
                    crate::agent_chat::fetch_transcript_snapshot_with_options(
                        &b,
                        &cache,
                        &host_id,
                        &resolved_sid,
                        &resolved_path,
                        resolved_kind,
                        &fallback_title,
                        is_working,
                        force_reload,
                        load_earlier,
                    )
                    .await?
                } else {
                    make_empty_snap()
                };

                // Self-healing post-fetch verification for existing auto-bound sessions:
                // 1) Guard 1: parsed transcript CWD conflicts with the live pane's known CWD.
                // 2) Guard 2: live VT screen fingerprints disagree with bound turns, or a non-exact
                //    binding can be upgraded to a deterministic OS-level PID match.
                if !user_selected && !did_discover && !snap.session_path.is_empty() {
                    let is_exact = cache.is_binding_exact_pid(&host_id, &block_id, &snap.session_path);
                    let cwd_conflict = !is_exact
                        && cwd.as_deref().is_some_and(|pane_cwd| {
                            snap.cwd
                                .as_deref()
                                .is_some_and(|sc| !crate::agent_chat::paths_match_cwd(sc, pane_cwd))
                        });
                    if cwd_conflict {
                        if let Ok(disc) = crate::agent_chat::discover_host_sessions_for_pane(
                            &b,
                            &host_id,
                            cwd.as_deref(),
                            kind,
                            title.as_deref(),
                            &fingerprints,
                            &pane_pids,
                        )
                        .await
                        {
                            let picked = crate::agent_chat::select_best_session_candidate(
                                &disc.candidates,
                                kind,
                                cwd.as_deref(),
                                None,
                                disc.exact_session_id.as_deref(),
                                screen_state,
                            )
                            .cloned();
                            let exact_pid = disc.exact_session_id.is_some()
                                && picked
                                    .as_ref()
                                    .is_some_and(|c| Some(c.id.as_str()) == disc.exact_session_id.as_deref());
                            cache.record_pane_auto_binding(
                                &host_id,
                                &block_id,
                                picked.as_ref().map(|c| c.id.as_str()),
                                picked.as_ref().map(|c| c.path.as_str()),
                                picked.as_ref().and_then(|c| c.cwd.as_deref()),
                                &pane_pids,
                                cwd.as_deref(),
                                exact_pid,
                            );
                            available_sessions = disc.candidates;
                            match picked {
                                Some(cand) if cand.path != snap.session_path => {
                                    let ft = if cand.title.trim().is_empty() {
                                        title.clone().unwrap_or_default()
                                    } else {
                                        cand.title.clone()
                                    };
                                    if let Ok(rebound) =
                                        crate::agent_chat::fetch_transcript_snapshot_with_options(
                                            &b,
                                            &cache,
                                            &host_id,
                                            &cand.id,
                                            &cand.path,
                                            cand.agent,
                                            &ft,
                                            is_working,
                                            true,
                                            false,
                                        )
                                        .await
                                    {
                                        snap = rebound;
                                    }
                                }
                                None => {
                                    snap = make_empty_snap();
                                }
                                _ => {}
                            }
                        }
                    } else {
                        let fp_conflict = screen_state
                            == crate::agent_chat::LiveScreenSessionState::Ongoing
                            && fingerprints.len() >= 2
                            && !snap.turns.is_empty()
                            && crate::agent_chat::snapshot_matches_screen_fingerprints(
                                &snap,
                                &fingerprints,
                            ) == 0;
                        let needs_exact_upgrade = !is_exact
                            && !pane_pids.is_empty()
                            && matches!(
                                kind,
                                crate::agent_chat::AgentKind::Agy
                                    | crate::agent_chat::AgentKind::Claude
                                    | crate::agent_chat::AgentKind::Omp
                            );
                        let should_probe = (fp_conflict
                            && cache.should_verify_binding_now(
                                &host_id,
                                &block_id,
                                std::time::Duration::from_secs(6),
                            ))
                            || (needs_exact_upgrade
                                && cache.should_verify_binding_now(
                                    &host_id,
                                    &block_id,
                                    std::time::Duration::from_secs(8),
                                ));
                        if should_probe {
                            cache.mark_binding_verified(&host_id, &block_id);
                            if let Ok(disc) = crate::agent_chat::discover_host_sessions_for_pane(
                                &b,
                                &host_id,
                                cwd.as_deref(),
                                kind,
                                title.as_deref(),
                                &fingerprints,
                                &pane_pids,
                            )
                            .await
                            {
                                let decision = crate::agent_chat::pick_verified_rebind_candidate(
                                    &snap.session_id,
                                    &snap.session_path,
                                    &disc,
                                    kind,
                                    cwd.as_deref(),
                                    screen_state,
                                    fp_conflict,
                                )
                                .map(|opt| opt.cloned());
                                match decision {
                                    None => {
                                        if disc.exact_session_id.as_deref()
                                            == Some(snap.session_id.as_str())
                                        {
                                            cache.record_pane_auto_binding(
                                                &host_id,
                                                &block_id,
                                                Some(&snap.session_id),
                                                Some(&snap.session_path),
                                                snap.cwd.as_deref(),
                                                &pane_pids,
                                                cwd.as_deref(),
                                                true,
                                            );
                                        }
                                    }
                                    Some(None) => {
                                        cache.record_pane_auto_binding(
                                            &host_id,
                                            &block_id,
                                            None,
                                            None,
                                            None,
                                            &pane_pids,
                                            cwd.as_deref(),
                                            false,
                                        );
                                        available_sessions = disc.candidates;
                                        snap = make_empty_snap();
                                    }
                                    Some(Some(cand)) => {
                                        let exact_pid = disc.exact_session_id.as_deref()
                                            == Some(cand.id.as_str());
                                        cache.record_pane_auto_binding(
                                            &host_id,
                                            &block_id,
                                            Some(&cand.id),
                                            Some(&cand.path),
                                            cand.cwd.as_deref(),
                                            &pane_pids,
                                            cwd.as_deref(),
                                            exact_pid,
                                        );
                                        available_sessions = disc.candidates;
                                        let ft = if cand.title.trim().is_empty() {
                                            title.clone().unwrap_or_default()
                                        } else {
                                            cand.title.clone()
                                        };
                                        if let Ok(rebound) =
                                            crate::agent_chat::fetch_transcript_snapshot_with_options(
                                                &b,
                                                &cache,
                                                &host_id,
                                                &cand.id,
                                                &cand.path,
                                                cand.agent,
                                                &ft,
                                                is_working,
                                                true,
                                                false,
                                            )
                                            .await
                                        {
                                            snap = rebound;
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                if snap.cwd.is_none() {
                    snap.cwd = cwd;
                }
                if !available_sessions.is_empty() {
                    snap.available_sessions = available_sessions;
                }
                if let Some(ref plain) = live_plain {
                    snap.vt_screen_lines = crate::agent_chat::extract_vt_screen_lines(plain, 26);
                    let live_model = crate::agent_chat::extract_vt_live_model(plain);
                    let effective_model = live_model.as_deref().or(snap.model.as_deref());
                    let vt_usage = crate::agent_chat::extract_vt_usage_and_limits_for_model(
                        plain,
                        snap.agent,
                        effective_model,
                    );
                    snap.usage = crate::agent_chat::merge_usage(
                        snap.usage.take(),
                        vt_usage,
                        snap.model.as_deref(),
                        snap.agent,
                    );
                    if let Some(resolved_model) =
                        snap.usage.as_ref().and_then(|u| u.model.clone())
                    {
                        snap.model = Some(resolved_model);
                    }
                    if matches!(status_state.as_deref(), Some("working") | Some("blocked")) {
                        snap.live_tail_lines =
                            crate::agent_chat::extract_live_activity_lines(plain, 6);
                    }
                }
                if status_state.as_deref() == Some("blocked") {
                    snap.pending_approval = crate::agent_chat::extract_pending_approval(
                        live_plain.as_deref(),
                        snap.agent,
                        &snap.turns,
                        status_title.as_deref(),
                        status_msg.as_deref(),
                    );
                }
                let quota_model = snap
                    .usage
                    .as_ref()
                    .and_then(|u| u.model.clone())
                    .or_else(|| snap.model.clone());
                cache.merge_and_cache_quota(
                    &host_id,
                    snap.agent,
                    quota_model.as_deref(),
                    &mut snap.usage,
                );
                Ok(snap)
            }
            .await;
            let _ = tx.send(res).await;
        });
        rx
    }

    /// Run the agent's own interactive `/usage` (or `/status` for Codex) inside the pane's live
    /// PTY, scrape the resulting `5h` / `7d` quota from `libghostty-vt`, store it in
    /// `TranscriptTailCache`, and cleanly dismiss the TUI modal with `Esc`.
    ///
    /// Never spawns any external CLI subprocess or out-of-band API query.
    #[allow(clippy::too_many_arguments)]
    pub fn agent_chat_probe_usage_via_slash(
        self: &Arc<Self>,
        cache: Arc<crate::agent_chat::TranscriptTailCache>,
        host_id: String,
        session_id: String,
        block_id: String,
        agent: crate::agent_chat::AgentKind,
        active_model: Option<String>,
        manual: bool,
    ) -> async_channel::Receiver<anyhow::Result<Option<crate::agent_chat::AgentUsageSummary>>> {
        let (tx, rx) = async_channel::bounded(1);
        let b = self.clone();
        self.rt.spawn(async move {
            let res: anyhow::Result<Option<crate::agent_chat::AgentUsageSummary>> = async {
                let cmd = match agent {
                    crate::agent_chat::AgentKind::Codex => "/status",
                    crate::agent_chat::AgentKind::Agy | crate::agent_chat::AgentKind::Claude => {
                        "/usage"
                    }
                    crate::agent_chat::AgentKind::Omp
                    | crate::agent_chat::AgentKind::Pi
                    | crate::agent_chat::AgentKind::OpenCode
                    | crate::agent_chat::AgentKind::Hermes
                    | crate::agent_chat::AgentKind::Unknown => return Ok(None),
                };

                let pane_is_busy = |backend: &Arc<Backend>, hid: &str, bid: &str| -> bool {
                    backend
                        .snapshots()
                        .into_iter()
                        .find(|h| h.config.id == hid)
                        .and_then(|h| h.blocks.get(bid).cloned())
                        .is_some_and(|m| {
                            m.top_status()
                                .is_some_and(|s| matches!(s.state.as_str(), "working" | "blocked"))
                        })
                };

                if pane_is_busy(&b, &host_id, &block_id) {
                    return Ok(None);
                }

                if !cache.try_begin_slash_usage_probe(
                    &host_id,
                    &block_id,
                    agent,
                    active_model.as_deref(),
                    manual,
                ) {
                    return Ok(None);
                }

                struct ProbeGuard {
                    cache: Arc<crate::agent_chat::TranscriptTailCache>,
                    host_id: String,
                    block_id: String,
                }
                impl Drop for ProbeGuard {
                    fn drop(&mut self) {
                        self.cache
                            .finish_slash_usage_probe(&self.host_id, &self.block_id);
                    }
                }
                let _guard = ProbeGuard {
                    cache: cache.clone(),
                    host_id: host_id.clone(),
                    block_id: block_id.clone(),
                };

                // Ensure the live VT stream is attached (e.g., in Chat mode on mobile/desktop)
                // so we can read the real TUI screen before and after typing `/usage`.
                let term_state = b.ensure_terminal(&host_id, &session_id, &block_id);
                let read_plain = |ts: &Arc<LiveTerminalState>| -> String {
                    ts.snapshot_frame().plain_text()
                };

                let mut before_plain = read_plain(&term_state);
                if before_plain.trim().is_empty() {
                    let attach_start = std::time::Instant::now();
                    while attach_start.elapsed() < Duration::from_millis(3_000) {
                        tokio::time::sleep(Duration::from_millis(100)).await;
                        before_plain = read_plain(&term_state);
                        if !before_plain.trim().is_empty() {
                            break;
                        }
                    }
                }
                if before_plain.trim().is_empty() {
                    return Ok(None);
                }

                let before_plan = crate::agent_chat::extract_vt_usage_and_limits_for_model(
                    &before_plain,
                    agent,
                    active_model.as_deref(),
                )
                .plan_label
                .filter(|p| p != "Sub");

                let before_low = before_plain.to_ascii_lowercase();
                let mut last_esc_sent: Option<std::time::Instant> = None;

                // If the `/usage` / `/status` overlay is already genuinely open (contains real
                // quota rows or active loading indicator), scrape it and dismiss with a single Esc.
                if crate::agent_chat::looks_like_usage_overlay(&before_plain, agent) {
                    let mut parsed = crate::agent_chat::extract_vt_usage_and_limits_for_model(
                        &before_plain,
                        agent,
                        active_model.as_deref(),
                    );
                    let is_loading_overlay = before_low.contains("loading quota")
                        || before_low.contains("fetching usage");
                    if !parsed.quota_windows.is_empty() || is_loading_overlay {
                        if parsed.plan_label.as_deref().is_none_or(|p| p == "Sub") {
                            if let Some(ref bp) = before_plan {
                                parsed.plan_label = Some(bp.clone());
                            }
                        }
                        if !parsed.quota_windows.is_empty() {
                            cache.store_quota(
                                &host_id,
                                agent,
                                active_model.as_deref(),
                                parsed.plan_label.clone(),
                                parsed.quota_windows.clone(),
                                parsed.cost_label.clone(),
                            );
                        }
                        // Send a SINGLE Esc and wait up to 1.4s for the modal to close; never send
                        // rapid consecutive Esc presses (which trigger Rewind Conversation in agy/Claude).
                        b.send(HostCommand::WriteBlock {
                            host_id: host_id.clone(),
                            session_id: session_id.clone(),
                            block_id: block_id.clone(),
                            text: "\x1b".to_string(),
                        });
                        let dismiss_start = std::time::Instant::now();
                        while dismiss_start.elapsed() < Duration::from_millis(1_400) {
                            tokio::time::sleep(Duration::from_millis(150)).await;
                            let cur_after = read_plain(&term_state);
                            if !crate::agent_chat::looks_like_usage_overlay(&cur_after, agent) {
                                break;
                            }
                        }
                        return Ok((!parsed.quota_windows.is_empty()).then_some(parsed));
                    }
                }

                // Pre-flight safety: NEVER inject `/usage` if the user already has draft text
                // typed on the prompt line (prevents corrupting input or creating `/usage/usage`).
                if crate::agent_chat::prompt_input_draft_text(&before_plain).is_some() {
                    return Ok(None);
                }

                // Type the slash command directly into the running agent PTY.
                b.send(HostCommand::WriteBlock {
                    host_id: host_id.clone(),
                    session_id: session_id.clone(),
                    block_id: block_id.clone(),
                    text: cmd.to_string(),
                });

                // Poll briefly until the TUI echoes `cmd` into the composer (handles SSH/Tailscale
                // latency cleanly), while guarding against concurrent `/usage/usage` or unrelated input.
                let is_bad_draft = |draft: Option<&str>| -> bool {
                    draft.is_some_and(|d| {
                        let dl = d.trim().to_ascii_lowercase();
                        let first_tok = dl.split_whitespace().next().unwrap_or("");
                        let has_dup_cmd = dl.matches(cmd).count() >= 2
                            || (first_tok.len() > cmd.len() && first_tok.starts_with(cmd));
                        let unrelated = !first_tok.is_empty()
                            && first_tok != cmd
                            && !cmd.starts_with(first_tok);
                        has_dup_cmd || unrelated
                    })
                };
                let type_started = std::time::Instant::now();
                tokio::time::sleep(Duration::from_millis(120)).await;
                let bad_draft = loop {
                    let after_type = read_plain(&term_state);
                    let draft_after_type = crate::agent_chat::prompt_input_draft_text(&after_type);
                    let is_bad = is_bad_draft(draft_after_type.as_deref());
                    let exact_ready = draft_after_type
                        .as_deref()
                        .is_some_and(|d| d.trim().eq_ignore_ascii_case(cmd));
                    if is_bad
                        || exact_ready
                        || crate::agent_chat::looks_like_usage_overlay(&after_type, agent)
                        || type_started.elapsed() >= Duration::from_millis(550)
                    {
                        break is_bad;
                    }
                    tokio::time::sleep(Duration::from_millis(60)).await;
                };
                if pane_is_busy(&b, &host_id, &block_id) || bad_draft {
                    // Close autocomplete popup + clear the composer line without submitting
                    b.send(HostCommand::WriteBlock {
                        host_id: host_id.clone(),
                        session_id: session_id.clone(),
                        block_id: block_id.clone(),
                        text: "\x1b".to_string(),
                    });
                    tokio::time::sleep(Duration::from_millis(80)).await;
                    b.send(HostCommand::WriteBlock {
                        host_id: host_id.clone(),
                        session_id: session_id.clone(),
                        block_id: block_id.clone(),
                        text: "\x15".to_string(),
                    });
                    return Ok(None);
                }

                b.send(HostCommand::WriteBlock {
                    host_id: host_id.clone(),
                    session_id: session_id.clone(),
                    block_id: block_id.clone(),
                    text: "\r".to_string(),
                });

                // Wait for the agent TUI to render its `/usage` or `/status` output and scrape it.
                let started = std::time::Instant::now();
                tokio::time::sleep(Duration::from_millis(400)).await;
                let mut scraped: Option<crate::agent_chat::AgentUsageSummary> = None;
                let mut sent_retry_enter = false;
                let mut scroll_steps_sent: u8 = 0;
                let mut last_scroll_at: Option<std::time::Instant> = None;
                let wants_agy_3p = agent == crate::agent_chat::AgentKind::Agy
                    && crate::agent_chat::is_agy_third_party_model(active_model.as_deref());
                let max_wait = Duration::from_millis(if manual { 10_000 } else { 8_000 });
                while started.elapsed() < max_wait {
                    let now_plain = read_plain(&term_state);
                    let now_low = now_plain.to_ascii_lowercase();
                    let overlay_visible =
                        crate::agent_chat::looks_like_usage_overlay(&now_plain, agent)
                            || now_low.contains("loading quota")
                            || now_low.contains("fetching usage");
                    let agy_scrollable = agent == crate::agent_chat::AgentKind::Agy
                        && overlay_visible
                        && (now_low.contains("pgup/pgdown")
                            || now_low.contains("↑/↓")
                            || now_low.contains(" lines)"));
                    // Only abort on busy status when the `/usage` overlay itself is NOT on screen,
                    // because the overlay's own loading spinner can transiently look `working`.
                    if !overlay_visible && pane_is_busy(&b, &host_id, &block_id) {
                        break;
                    }
                    if now_plain != before_plain {
                        let parsed = crate::agent_chat::extract_vt_usage_and_limits_for_model(
                            &now_plain,
                            agent,
                            active_model.as_deref(),
                        );
                        if !parsed.quota_windows.is_empty() {
                            if let Some(ref mut prev) = scraped {
                                for qw in parsed.quota_windows {
                                    if let Some(ex) = prev.quota_windows.iter_mut().find(|w| w.label == qw.label) {
                                        ex.used_percent = qw.used_percent;
                                        if qw.reset_hint.is_some() {
                                            ex.reset_hint = qw.reset_hint;
                                        }
                                    } else {
                                        prev.quota_windows.push(qw);
                                    }
                                }
                                prev.quota_windows.sort_by_key(|w| match w.label.as_str() {
                                    "5h" => 0,
                                    "24h" => 1,
                                    "7d" => 2,
                                    _ => 3,
                                });
                                if prev.plan_label.as_deref().is_none_or(|p| p == "Sub")
                                    && parsed.plan_label.is_some()
                                {
                                    prev.plan_label = parsed.plan_label;
                                }
                            } else {
                                scraped = Some(parsed);
                            }
                            let have_both_complete = scraped.as_ref().is_some_and(|s| {
                                s.quota_windows.len() >= 2
                                    && s.quota_windows.iter().all(|w| w.reset_hint.is_some())
                            });
                            let have_both_windows = scraped
                                .as_ref()
                                .is_some_and(|s| s.quota_windows.len() >= 2);
                            if have_both_complete
                                || (have_both_windows
                                    && started.elapsed() >= Duration::from_millis(1_200))
                                || (!agy_scrollable
                                    && !wants_agy_3p
                                    && started.elapsed() >= Duration::from_millis(1_400))
                                || (scroll_steps_sent >= 2
                                    && last_scroll_at.is_some_and(|t| {
                                        t.elapsed() >= Duration::from_millis(900)
                                    }))
                            {
                                break;
                            }
                        } else if !sent_retry_enter && started.elapsed() >= Duration::from_millis(550) {
                            let loading_or_overlay = overlay_visible
                                || now_low.contains("fetching")
                                || now_low.contains("loading");
                            let still_exact_cmd =
                                crate::agent_chat::prompt_input_draft_text(&now_plain)
                                    .as_deref()
                                    .is_some_and(|d| d.trim().eq_ignore_ascii_case(cmd));
                            if !loading_or_overlay && still_exact_cmd {
                                sent_retry_enter = true;
                                b.send(HostCommand::WriteBlock {
                                    host_id: host_id.clone(),
                                    session_id: session_id.clone(),
                                    block_id: block_id.clone(),
                                    text: "\r".to_string(),
                                });
                            }
                        }
                        // On shorter/narrower terminals (e.g. phones or 24-row split panes),
                        // `agy`'s `/usage` view only fits 9–10 lines at a time, pushing `Five Hour
                        // Limit Remaining` (Gemini) and `CLAUDE AND GPT MODELS` (3p) below the fold.
                        // Scroll down gently for Gemini (5 lines keeps header+bar+reset together)
                        // or PageDown for 3p models (up to 2 steps).
                        let ready_to_scroll = match last_scroll_at {
                            None => started.elapsed() >= Duration::from_millis(750),
                            Some(t) => t.elapsed() >= Duration::from_millis(750),
                        };
                        if (wants_agy_3p || agy_scrollable)
                            && scroll_steps_sent < 2
                            && overlay_visible
                            && !now_low.contains("loading quota")
                            && ready_to_scroll
                            && scraped.as_ref().is_none_or(|s| s.quota_windows.len() < 2)
                        {
                            scroll_steps_sent += 1;
                            last_scroll_at = Some(std::time::Instant::now());
                            let scroll_seq = if wants_agy_3p {
                                "\x1b[6~"
                            } else {
                                "\x1b[B\x1b[B\x1b[B\x1b[B\x1b[B"
                            };
                            b.send(HostCommand::WriteBlock {
                                host_id: host_id.clone(),
                                session_id: session_id.clone(),
                                block_id: block_id.clone(),
                                text: scroll_seq.to_string(),
                            });
                        }
                    }
                    tokio::time::sleep(Duration::from_millis(200)).await;
                }

                // Double-Esc-safe cleanup: dismiss any open `/usage` / `/status` overlay AND clear
                // any unsubmitted `/usage` text, enforcing >= 1.4s between any two Esc presses so
                // `agy` / Claude Code's double-Esc `Rewind Conversation` modal can never be triggered.
                let cur_before = read_plain(&term_state);
                let cur_low = cur_before.to_ascii_lowercase();
                if cur_low.contains("rewind conversation") {
                    b.send(HostCommand::WriteBlock {
                        host_id: host_id.clone(),
                        session_id: session_id.clone(),
                        block_id: block_id.clone(),
                        text: "\x1b".to_string(),
                    });
                    tokio::time::sleep(Duration::from_millis(200)).await;
                } else {
                    let overlay_open =
                        crate::agent_chat::looks_like_usage_overlay(&cur_before, agent);
                    let leftover_cmd = crate::agent_chat::prompt_input_draft_text(&cur_before)
                        .is_some_and(|d| d.to_ascii_lowercase().contains(cmd));
                    if (overlay_open || (scraped.is_some() && !leftover_cmd))
                        && (overlay_open || !pane_is_busy(&b, &host_id, &block_id))
                    {
                        b.send(HostCommand::WriteBlock {
                            host_id: host_id.clone(),
                            session_id: session_id.clone(),
                            block_id: block_id.clone(),
                            text: "\x1b".to_string(),
                        });
                        last_esc_sent = Some(std::time::Instant::now());
                        let wait_start = std::time::Instant::now();
                        while wait_start.elapsed() < Duration::from_millis(1_400) {
                            tokio::time::sleep(Duration::from_millis(150)).await;
                            let cur_after = read_plain(&term_state);
                            if !crate::agent_chat::looks_like_usage_overlay(&cur_after, agent) {
                                break;
                            }
                        }
                        // Only send a single retry Esc if the usage overlay is STILL genuinely open
                        // after >= 1.4s (safely outside double-Esc Rewind timing).
                        let cur_retry = read_plain(&term_state);
                        if crate::agent_chat::looks_like_usage_overlay(&cur_retry, agent) {
                            b.send(HostCommand::WriteBlock {
                                host_id: host_id.clone(),
                                session_id: session_id.clone(),
                                block_id: block_id.clone(),
                                text: "\x1b".to_string(),
                            });
                            last_esc_sent = Some(std::time::Instant::now());
                            tokio::time::sleep(Duration::from_millis(300)).await;
                        }
                    }

                    // Clear any leftover unsubmitted `/usage` draft using Ctrl+U first (never triggers Rewind).
                    let cur_draft = read_plain(&term_state);
                    if !pane_is_busy(&b, &host_id, &block_id)
                        && crate::agent_chat::prompt_input_draft_text(&cur_draft)
                            .is_some_and(|d| d.to_ascii_lowercase().contains(cmd))
                    {
                        b.send(HostCommand::WriteBlock {
                            host_id: host_id.clone(),
                            session_id: session_id.clone(),
                            block_id: block_id.clone(),
                            text: "\x15".to_string(),
                        });
                        tokio::time::sleep(Duration::from_millis(180)).await;
                        let cur_after_u = read_plain(&term_state);
                        if !pane_is_busy(&b, &host_id, &block_id)
                            && crate::agent_chat::prompt_input_draft_text(&cur_after_u)
                                .is_some_and(|d| d.to_ascii_lowercase().contains(cmd))
                        {
                            if let Some(prev_esc) = last_esc_sent {
                                let elapsed = prev_esc.elapsed();
                                if elapsed < Duration::from_millis(1_400) {
                                    tokio::time::sleep(Duration::from_millis(1_400) - elapsed)
                                        .await;
                                }
                            }
                            b.send(HostCommand::WriteBlock {
                                host_id: host_id.clone(),
                                session_id: session_id.clone(),
                                block_id: block_id.clone(),
                                text: "\x1b".to_string(),
                            });
                            tokio::time::sleep(Duration::from_millis(150)).await;
                            b.send(HostCommand::WriteBlock {
                                host_id: host_id.clone(),
                                session_id: session_id.clone(),
                                block_id: block_id.clone(),
                                text: "\x15".to_string(),
                            });
                            tokio::time::sleep(Duration::from_millis(120)).await;
                        }
                    }
                }

                if let Some(ref mut u) = scraped {
                    if u.plan_label.as_deref().is_none_or(|p| p == "Sub") {
                        if let Some(ref bp) = before_plan {
                            u.plan_label = Some(bp.clone());
                        }
                    }
                    cache.store_quota(
                        &host_id,
                        agent,
                        active_model.as_deref(),
                        u.plan_label.clone(),
                        u.quota_windows.clone(),
                        u.cost_label.clone(),
                    );
                }

                Ok(scraped)
            }
            .await;
            let _ = tx.send(res).await;
        });
        rx
    }

    /// Fetch and downscale a thumbnail JPEG for an image referenced in an agent transcript.
    pub fn agent_chat_fetch_thumb(
        self: &Arc<Self>,
        host_id: String,
        raw_path: String,
        cwd: Option<String>,
        max_dim: u32,
        proxy: Option<String>,
        ignore_tls: bool,
    ) -> async_channel::Receiver<anyhow::Result<Vec<u8>>> {
        let (tx, rx) = async_channel::bounded(1);
        let b = self.clone();
        self.rt.spawn(async move {
            let res = async {
                let source = crate::image_preview::ImagePreviewSource::from_raw(raw_path, cwd);
                let (raw_bytes, _) = b
                    .fetch_image_preview(host_id, source, proxy, ignore_tls)
                    .recv()
                    .await??;
                let (jpeg, _, _) =
                    crate::agent_chat::encode_thumbnail_jpeg(&raw_bytes, max_dim.clamp(64, 1024))?;
                Ok(jpeg)
            }
            .await;
            let _ = tx.send(res).await;
        });
        rx
    }

    /// List selectable models & effort options for the graphical Chat Mode model picker.
    pub fn agent_chat_list_models(
        self: &Arc<Self>,
        host_id: String,
        session_id: String,
        block_id: String,
        agent: crate::agent_chat::AgentKind,
        force_refresh: bool,
    ) -> async_channel::Receiver<anyhow::Result<crate::agent_chat::AgentModelCatalog>> {
        let (tx, rx) = async_channel::bounded(1);
        let b = self.clone();
        self.rt.spawn(async move {
            let res = crate::agent_chat::list_agent_models(
                &b,
                &host_id,
                &session_id,
                &block_id,
                agent,
                force_refresh,
            )
            .await;
            let _ = tx.send(res).await;
        });
        rx
    }

    /// Switch the active model and/or thinking effort level in the background without opening
    /// the inline terminal picker.
    #[allow(clippy::too_many_arguments)]
    pub fn agent_chat_switch_model(
        self: &Arc<Self>,
        host_id: String,
        session_id: String,
        block_id: String,
        agent: crate::agent_chat::AgentKind,
        model_id: Option<String>,
        model_label: Option<String>,
        effort: Option<String>,
    ) -> async_channel::Receiver<anyhow::Result<()>> {
        let (tx, rx) = async_channel::bounded(1);
        let b = self.clone();
        self.rt.spawn(async move {
            let res = crate::agent_chat::switch_agent_model(
                &b,
                &host_id,
                &session_id,
                &block_id,
                agent,
                model_id.as_deref(),
                model_label.as_deref(),
                effort.as_deref(),
            )
            .await;
            let _ = tx.send(res).await;
        });
        rx
    }

    /// Submit a user prompt to the pane's underlying PTY.
    ///
    /// Single-line `/commands` (e.g. `/model`, `/compact`, `/clear`, `/cost`) are typed directly via
    /// `WriteBlock` rather than bracketed paste so Claude Code, Codex, and Antigravity CLI TUIs
    /// trigger their slash-command parser reliably. Regular / multi-line prompts use bracketed paste.
    pub fn agent_chat_send_prompt(
        self: &Arc<Self>,
        host_id: String,
        session_id: String,
        block_id: String,
        text: String,
    ) {
        self.agent_chat_send_prompt_with_submit(host_id, session_id, block_id, text, "\r");
    }

    /// Variant of [`Self::agent_chat_send_prompt`] allowing a custom submit key sequence
    /// (for example `"\x1bm"` (`Alt+M`) to send immediately while `agy` is busy in Queue mode).
    pub fn agent_chat_send_prompt_with_submit(
        self: &Arc<Self>,
        host_id: String,
        session_id: String,
        block_id: String,
        text: String,
        submit_seq: &str,
    ) {
        let is_slash_cmd = text.trim_start().starts_with('/') && !text.contains('\n');
        if is_slash_cmd {
            self.send(HostCommand::WriteBlock {
                host_id: host_id.clone(),
                session_id: session_id.clone(),
                block_id: block_id.clone(),
                text: text.trim().to_string(),
            });
            let b = self.clone();
            self.rt.spawn(async move {
                tokio::time::sleep(Duration::from_millis(100)).await;
                b.send(HostCommand::WriteBlock {
                    host_id,
                    session_id,
                    block_id,
                    text: "\r".to_string(),
                });
            });
        } else {
            let submit = if submit_seq.is_empty() {
                "\r".to_string()
            } else {
                submit_seq.to_string()
            };
            self.send(HostCommand::PasteBlock {
                host_id: host_id.clone(),
                session_id: session_id.clone(),
                block_id: block_id.clone(),
                text,
            });
            let b = self.clone();
            self.rt.spawn(async move {
                tokio::time::sleep(Duration::from_millis(150)).await;
                b.send(HostCommand::WriteBlock {
                    host_id,
                    session_id,
                    block_id,
                    text: submit,
                });
            });
        }
    }

    /// Upload/stage `attachments` into the pane's underlying PTY (via local save, Rex WebSocket
    /// upload, `herdr-core` `terminal.put`, or SSH fallback), then paste optional `text` and press Enter.
    pub fn agent_chat_send_prompt_with_attachments(
        self: &Arc<Self>,
        host_id: String,
        session_id: String,
        block_id: String,
        text: String,
        attachments: Vec<FileAttachment>,
    ) {
        self.agent_chat_send_prompt_with_attachments_and_submit(
            host_id,
            session_id,
            block_id,
            text,
            attachments,
            "\r",
        );
    }

    /// Variant of [`Self::agent_chat_send_prompt_with_attachments`] allowing a custom submit key
    /// sequence (such as `"\x1bm"` (`Alt+M`) for immediate `agy` mid-turn submission).
    pub fn agent_chat_send_prompt_with_attachments_and_submit(
        self: &Arc<Self>,
        host_id: String,
        session_id: String,
        block_id: String,
        text: String,
        attachments: Vec<FileAttachment>,
        submit_seq: &str,
    ) {
        if attachments.is_empty() {
            if !text.trim().is_empty() {
                self.agent_chat_send_prompt_with_submit(
                    host_id, session_id, block_id, text, submit_seq,
                );
            }
            return;
        }
        let submit = if submit_seq.is_empty() {
            "\r".to_string()
        } else {
            submit_seq.to_string()
        };
        let b = self.clone();
        self.rt.spawn(async move {
            if b.handle_attach_files(
                host_id.clone(),
                session_id.clone(),
                block_id.clone(),
                attachments,
            )
            .await
            .is_err()
            {
                return;
            }
            // Give Claude Code / Codex / agy time to ingest the pasted image path(s)
            // before sending accompanying prompt text and submit key (`\r` or `\x1bm`).
            tokio::time::sleep(Duration::from_millis(450)).await;
            let trimmed = text.trim();
            if !trimmed.is_empty() {
                b.send(HostCommand::PasteBlock {
                    host_id: host_id.clone(),
                    session_id: session_id.clone(),
                    block_id: block_id.clone(),
                    text: format!(" {trimmed}"),
                });
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            b.send(HostCommand::WriteBlock {
                host_id,
                session_id,
                block_id,
                text: submit,
            });
        });
    }

    /// Upload and paste attachments synchronously on the backend Tokio runtime, returning only
    /// after remote upload and terminal paste have completed (or failing with an error message).
    pub fn attach_files_blocking(
        self: &Arc<Self>,
        host_id: String,
        session_id: String,
        block_id: String,
        items: Vec<FileAttachment>,
    ) -> Result<(), String> {
        if items.is_empty() {
            return Ok(());
        }
        let b = self.clone();
        self.rt.block_on(async move {
            b.handle_attach_files(host_id, session_id, block_id, items).await
        })
    }

    pub fn mark_seen(self: &Arc<Self>, host_id: &str, block_id: &str) {
        let mut changed = false;
        let mut is_herdr = false;
        if let Ok(mut snaps) = self.snapshots.write() {
            if let Some(h) = snaps.iter_mut().find(|h| h.config.id == host_id) {
                is_herdr = h.config.backend == HostBackend::HerdrCore;
                if let Some(b) = h.blocks.get_mut(block_id) {
                    changed = b.acknowledge_done_on_focus();
                }
            }
        }
        if changed {
            self.notify_ui();
        }
        if is_herdr {
            let b = self.clone();
            let hid = host_id.to_string();
            let bid = block_id.to_string();
            self.rt.spawn(async move {
                b.sync_herdr_seen_label(&hid, &bid).await;
            });
        }
    }

    async fn sync_herdr_seen_label(&self, host_id: &str, block_id: &str) {
        let Some(rt) = self.herdr_for(host_id).await else {
            return;
        };
        let turn_to_write = {
            let mut terms = rt.terminals.lock().await;
            let Some(t) = terms.get_mut(block_id) else {
                return;
            };
            let current_seen = t.herdr_seen_turn();
            let has_done = t
                .status
                .as_ref()
                .is_some_and(|s| s.state == "done")
                || t.records.values().any(|s| s.state == "done");
            // Follow `herdr-app` `docs/labels.md`: raise `herdr.seen=<turn>` only when turn > seen
            // (or when missing and turn > 0 or status is `done`) so we don't clobber a peer's "mark unread".
            let should_write = match current_seen {
                Some(seen) => t.turn > seen,
                None => t.turn > 0 || has_done,
            };
            if should_write {
                t.labels.insert("herdr.seen".to_string(), t.turn.to_string());
                Some(t.turn)
            } else {
                None
            }
        };
        if let Some(turn) = turn_to_write {
            // Immediately refresh UI snapshot so `done` transitions to `idle` without waiting for RPC round-trip
            self.sync_herdr_snapshot_with_targets(
                host_id,
                &rt,
                false,
                HerdrSyncTargets::none(),
                &HashSet::new(),
            )
            .await;
            if let Some(client) = rt.client.lock().await.clone() {
                let mut labels = HashMap::new();
                labels.insert("herdr.seen".to_string(), turn.to_string());
                let _ = client.set_terminal_labels(block_id, labels).await;
            }
        }
    }

    fn spawn_host_loop(self: &Arc<Self>, config: HostConfig) {
        if config.backend == HostBackend::HerdrCore {
            self.spawn_herdr_host_loop(config);
            return;
        }
        let b = self.clone();
        let host_id = config.id.clone();
        let (cancel_tx, mut cancel_rx) = watch::channel(false);
        let (reconnect_tx, mut reconnect_rx) = mpsc::unbounded_channel();
        let client_slot: Arc<Mutex<Option<ControlClient>>> = Arc::new(Mutex::new(None));

        let rh = self.running_hosts.clone();
        let slot_for_map = client_slot.clone();
        let hid_map = host_id.clone();
        self.rt.spawn(async move {
            rh.lock().await.insert(
                hid_map,
                RunningHost {
                    driver: HostDriver::Rex(slot_for_map),
                    cancel: cancel_tx,
                    reconnect_tx,
                },
            );

            let candidates = config.all_transport_urls();
            let mut url_idx = 0usize;
            let mut reconnect_token: Option<String> = None;
            let mut attempts = 0u32;
            let mut pass_failures = 0usize;

            loop {
                if *cancel_rx.borrow() {
                    break;
                }
                let (url, is_backup) = candidates[url_idx % candidates.len()].clone();
                b.update_host(&host_id, |h| {
                    h.status = ConnStatus::Connecting;
                    h.active_url = url.clone();
                    h.using_backup = is_backup;
                });

                let connect_res = if candidates.len() > 1 {
                    match tokio::time::timeout(
                        Duration::from_secs(12),
                        ControlClient::connect(&url, reconnect_token.as_deref()),
                    )
                    .await
                    {
                        Ok(r) => r,
                        Err(_) => Err(anyhow::anyhow!("connection timed out ({url})")),
                    }
                } else {
                    ControlClient::connect(&url, reconnect_token.as_deref()).await
                };

                match connect_res {
                    Ok((client, mut ev_rx, mut closed_rx)) => {
                        pass_failures = 0;
                        if let Some(tok) = client.welcome.reconnect_token.clone() {
                            reconnect_token = Some(tok);
                        }
                        *client_slot.lock().await = Some(client.clone());

                        // Bootstrap sessions
                        let boot_res = async {
                            let list: SessionList = client.call_as("session.list", None).await?;
                            let ids: Vec<String> = list.sessions.iter().map(|s| s.session_id.clone()).collect();
                            let boot: BootstrapResult = client
                                .call_as(
                                    "session.bootstrap",
                                    Some(json!({
                                        "event_scope": "session",
                                        "attach_session_ids": ids,
                                    })),
                                )
                                .await?;
                            Ok::<BootstrapResult, anyhow::Error>(boot)
                        }
                        .await;

                        match boot_res {
                            Ok(boot) => {
                                let sessions: Vec<SessionSummary> =
                                    boot.attached_sessions.iter().map(|a| a.session.clone()).collect();
                                let views: HashMap<String, SessionView> = boot
                                    .attached_sessions
                                    .iter()
                                    .map(|a| (a.session.session_id.clone(), a.view.clone()))
                                    .collect();
                                let view_list: Vec<SessionView> = views.values().cloned().collect();
                                let self_cid = client.welcome.client_id.clone();
                                let cached_m = b.cached_metrics_for_host(&host_id);
                                let mut came_online = false;
                                b.update_host(&host_id, |h| {
                                    came_online = h.status != ConnStatus::Online;
                                    h.status = ConnStatus::Online;
                                    h.error = None;
                                    if h.metrics.is_none() {
                                        h.metrics = cached_m.clone();
                                    }
                                    h.self_client_id = self_cid;
                                    h.sessions = sessions;
                                    h.views = views;
                                });
                                if came_online
                                    && b.metrics_enabled
                                        .load(std::sync::atomic::Ordering::Relaxed)
                                {
                                    b.metrics_wake.notify_one();
                                }
                                b.spawn_refresh_clients(host_id.clone(), client.clone());
                                b.spawn_probe_shell_catalog(host_id.clone());
                                b.bump_host_terminals_gen(&host_id);
                                for v in view_list {
                                    b.spawn_refresh_meta(host_id.clone(), client.clone(), v, true);
                                }
                            }
                            Err(e) => {
                                b.update_host(&host_id, |h| {
                                    h.status = ConnStatus::Offline;
                                    h.error = Some(e.to_string());
                                });
                                client.close();
                                *client_slot.lock().await = None;
                                let wait = Duration::from_millis((500u64 << attempts.min(5)).min(15_000));
                                attempts += 1;
                                tokio::select! {
                                    _ = sleep(wait) => continue,
                                    _ = reconnect_rx.recv() => { attempts = 0; continue; }
                                    _ = cancel_rx.changed() => break,
                                }
                            }
                        }

                        // Event loop until closed or cancelled
                        let close_reason = loop {
                            tokio::select! {
                                Some(ev) = ev_rx.recv() => {
                                    b.handle_event(&host_id, &client, ev.payload).await;
                                }
                                reason = &mut closed_rx => {
                                    break reason.unwrap_or_else(|_| "disconnected".into());
                                }
                                Some(()) = reconnect_rx.recv() => {
                                    client.close();
                                    break "reconnecting".into();
                                }
                                _ = cancel_rx.changed() => {
                                    client.close();
                                    return;
                                }
                            }
                        };

                        *client_slot.lock().await = None;
                        let is_manual_reconnect = close_reason == "reconnecting";
                        b.update_host(&host_id, |h| {
                            h.status = ConnStatus::Offline;
                            h.error = Some(close_reason);
                        });
                        // After a live connection drops (e.g. Wi-Fi <-> 5G switch) or on manual
                        // reconnect, reset to primary first so we prefer LAN when back home and
                        // quickly fail over to backup if primary is unreachable.
                        url_idx = 0;
                        pass_failures = 0;
                        attempts = 0;
                        if is_manual_reconnect {
                            continue;
                        }
                    }
                    Err(e) => {
                        pass_failures = pass_failures.saturating_add(1);
                        if candidates.len() > 1 {
                            url_idx = (url_idx + 1) % candidates.len();
                        }
                        b.update_host(&host_id, |h| {
                            h.status = ConnStatus::Offline;
                            h.error = Some(e.to_string());
                        });
                    }
                }

                // Fast-failover across primary -> backup within a single pass (300 ms);
                // only apply exponential backoff after every configured route has been tried.
                let wait = if candidates.len() > 1 && pass_failures > 0 && pass_failures < candidates.len() {
                    Duration::from_millis(300)
                } else {
                    if pass_failures >= candidates.len() {
                        pass_failures = 0;
                    }
                    let d = Duration::from_millis((500u64 << attempts.min(5)).min(15_000));
                    attempts = attempts.saturating_add(1);
                    d
                };
                tokio::select! {
                    _ = sleep(wait) => {}
                    _ = reconnect_rx.recv() => {
                        url_idx = 0;
                        pass_failures = 0;
                        attempts = 0;
                    }
                    _ = cancel_rx.changed() => break,
                }
            }
        });
    }

    fn update_host(&self, host_id: &str, f: impl FnOnce(&mut HostSnapshot)) {
        if let Ok(mut snaps) = self.snapshots.write() {
            if let Some(h) = snaps.iter_mut().find(|h| h.config.id == host_id) {
                f(h);
            }
        }
        self.notify_ui();
    }

    async fn handle_event(self: &Arc<Self>, host_id: &str, client: &ControlClient, ev: Value) {
        let Some(ev_type) = ev.get("type").and_then(|v| v.as_str()) else {
            return;
        };
        let payload = ev.get("payload").cloned().unwrap_or_else(|| json!({}));
        match ev_type {
            "session_created" => {
                if let Some(s_val) = payload.get("session") {
                    if let Ok(s) = serde_json::from_value::<SessionSummary>(s_val.clone()) {
                        let sid = s.session_id.clone();
                        self.update_host(host_id, |h| {
                            if !h.sessions.iter().any(|x| x.session_id == sid) {
                                h.sessions.push(s);
                            }
                        });
                        if let Ok(attached) = client
                            .call_as::<AttachResult>("session.attach", Some(json!({ "session_id": sid })))
                            .await
                        {
                            let v = attached.view;
                            self.update_host(host_id, |h| {
                                h.views.insert(sid.clone(), v.clone());
                            });
                            self.spawn_refresh_meta(host_id.to_string(), client.clone(), v, false);
                        }
                    }
                }
            }
            "session_destroyed" => {
                if let Some(sid) = payload.get("session_id").and_then(|v| v.as_str()) {
                    let mut gone_blocks = Vec::new();
                    self.update_host(host_id, |h| {
                        h.sessions.retain(|s| s.session_id != sid);
                        h.views.remove(sid);
                        h.blocks.retain(|bid, m| {
                            if m.session_id == sid {
                                gone_blocks.push(bid.clone());
                                false
                            } else {
                                true
                            }
                        });
                    });
                    for bid in gone_blocks {
                        self.drop_terminal(host_id, &bid);
                    }
                }
            }
            "session_moved" => {
                if let Ok(list) = client.call_as::<SessionList>("session.list", None).await {
                    self.update_host(host_id, |h| {
                        h.sessions = list.sessions;
                    });
                }
            }
            "client_connected" | "client_disconnected" | "client_updated" | "client_label_changed" => {
                self.spawn_refresh_clients(host_id.to_string(), client.clone());
            }
            "session_event" => {
                let Some(sid) = payload.get("session_id").and_then(|v| v.as_str()) else { return };
                let Some(inner) = payload.get("event") else { return };
                let inner_type = inner.get("type").and_then(|v| v.as_str()).unwrap_or("");
                let inner_p = inner.get("payload").cloned().unwrap_or_else(|| json!({}));
                match inner_type {
                    "session_view_changed" => {
                        let rev = inner_p.get("revision").and_then(|v| v.as_i64()).unwrap_or(0);
                        let held = self
                            .snapshots()
                            .into_iter()
                            .find(|h| h.config.id == host_id)
                            .and_then(|h| h.views.get(sid).map(|v| v.revision))
                            .unwrap_or(-1);
                        if rev > held {
                            if let Ok(view) = client
                                .call_as::<SessionView>("session.view", Some(json!({ "session_id": sid })))
                                .await
                            {
                                let v_clone = view.clone();
                                let mut need_client_refresh = false;
                                let mut became_empty = false;
                                self.update_host(host_id, |h| {
                                    let prev = h.views.get(sid);
                                    let prev_rev = prev.map(|v| v.revision).unwrap_or(-1);
                                    let prev_had_windows = prev.is_some_and(|v| !v.windows.is_empty());
                                    if prev_rev < view.revision {
                                        if prev_had_windows && view.windows.is_empty() {
                                            became_empty = true;
                                        }
                                        for w in &view.windows {
                                            for b in w.blocks() {
                                                if let Some(ref own) = b.owner {
                                                    if h.self_client_id.as_deref() != Some(own.as_str())
                                                        && !h.clients.contains_key(own)
                                                    {
                                                        need_client_refresh = true;
                                                    }
                                                }
                                            }
                                        }
                                        h.views.insert(sid.to_string(), view);
                                    }
                                });
                                if became_empty {
                                    let c = client.clone();
                                    let sid_owned = sid.to_string();
                                    tokio::spawn(async move {
                                        let _ = c
                                            .call("session.destroy", Some(json!({ "session_id": sid_owned })))
                                            .await;
                                    });
                                } else {
                                    if need_client_refresh {
                                        self.spawn_refresh_clients(host_id.to_string(), client.clone());
                                    }
                                    self.spawn_refresh_meta(host_id.to_string(), client.clone(), v_clone, false);
                                }
                            }
                        }
                    }
                    "session_label_changed" => {
                        if let Some(label) = inner_p.get("label").and_then(|v| v.as_str()) {
                            self.update_host(host_id, |h| {
                                for s in &mut h.sessions {
                                    if s.session_id == sid {
                                        s.label = label.to_string();
                                    }
                                }
                            });
                        }
                    }
                    "block_closed" => {
                        if let Some(bid) = inner_p.get("block_id").and_then(|v| v.as_str()) {
                            self.update_host(host_id, |h| {
                                h.blocks.remove(bid);
                            });
                            self.drop_terminal(host_id, bid);
                        }
                    }
                    "block_event" => {
                        self.handle_block_event(host_id, sid, &inner_p);
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    fn handle_block_event(&self, host_id: &str, sid: &str, p: &Value) {
        let Some(bid) = p.get("block_id").and_then(|v| v.as_str()) else { return };
        if p.get("creator_name").and_then(|v| v.as_str()) != Some(TERMINAL_CREATOR) {
            return;
        }
        let name = p.get("name").and_then(|v| v.as_str()).unwrap_or("");
        let data = p.get("payload").cloned().unwrap_or_else(|| json!({}));
        let now = now_epoch_ms();
        let mut probed_pwd: Option<String> = None;
        let mut changed = false;
        if let Ok(mut snaps) = self.snapshots.write() {
            if let Some(h) = snaps.iter_mut().find(|h| h.config.id == host_id) {
                let meta = h.blocks.entry(bid.to_string()).or_insert_with(|| {
                    changed = true;
                    BlockMeta {
                        session_id: sid.to_string(),
                        ..Default::default()
                    }
                });
                match name {
                    "title_changed" => {
                        let t = data.get("title").and_then(|v| v.as_str()).unwrap_or("");
                        if t != meta.title {
                            if !t.is_empty() {
                                meta.last_activity_ms = meta.last_activity_ms.max(now);
                            }
                            meta.title = t.to_string();
                            changed = true;
                        }
                    }
                    "pwd_changed" => {
                        let next_pwd = data.get("pwd").and_then(|v| v.as_str()).map(String::from);
                        if next_pwd != meta.pwd {
                            if next_pwd.is_some() {
                                meta.last_activity_ms = meta.last_activity_ms.max(now);
                            }
                            if let Some(ref p) = next_pwd {
                                probed_pwd = normalize_pwd_path(p);
                            }
                            meta.pwd = next_pwd;
                            changed = true;
                        }
                    }
                    "process_changed" => {
                        let fg = data.get("foreground");
                        let next_process = fg.and_then(|o| o.get("name")).and_then(|v| v.as_str()).map(String::from);
                        let next_invoked = fg.and_then(|o| o.get("invoked_path")).and_then(|v| v.as_str()).map(String::from);
                        let next_argv0 = fg.and_then(|o| o.get("argv0")).and_then(|v| v.as_str()).map(String::from);
                        let next_script = fg.and_then(|o| o.get("script")).and_then(|v| v.as_str()).map(String::from);
                        let next_fg_pid = fg
                            .and_then(|o| o.get("pid"))
                            .and_then(|v| v.as_i64())
                            .map(|p| p as i32)
                            .filter(|&p| p > 0);
                        let (next_anc_pids, next_anc_names): (Vec<i32>, Vec<String>) = data
                            .get("ancestors")
                            .and_then(|v| v.as_array())
                            .map(|arr| {
                                let mut pids = Vec::with_capacity(arr.len());
                                let mut names = Vec::with_capacity(arr.len());
                                for item in arr {
                                    if let Some(p) = item.get("pid").and_then(|v| v.as_i64()).map(|p| p as i32) {
                                        if p > 0 {
                                            pids.push(p);
                                        }
                                    }
                                    if let Some(n) = item.get("name").and_then(|v| v.as_str()) {
                                        if !n.trim().is_empty() {
                                            names.push(n.to_string());
                                        }
                                    }
                                }
                                (pids, names)
                            })
                            .unwrap_or_default();
                        if meta.process != next_process
                            || meta.invoked_path != next_invoked
                            || meta.argv0 != next_argv0
                            || meta.script != next_script
                            || meta.foreground_pid != next_fg_pid
                            || meta.ancestor_pids != next_anc_pids
                            || meta.ancestor_names != next_anc_names
                            || meta.exited
                        {
                            let prev_was_shell = meta.foreground_is_plain_shell();
                            let prev_prog = program_name(Some(meta));
                            let prev_disp = display_program(Some(meta));
                            meta.process = next_process;
                            meta.invoked_path = next_invoked;
                            meta.argv0 = next_argv0;
                            meta.script = next_script;
                            meta.foreground_pid = next_fg_pid;
                            meta.ancestor_pids = next_anc_pids;
                            meta.ancestor_names = next_anc_names;
                            meta.exited = false;
                            meta.prune_dead_owner_statuses();
                            // When a foreground program (such as `agy`, `claude`, `codex`, `opencode`,
                            // `hermes`, `pi`, `omp`, or `nvim`) exits back to an idle shell, clean up
                            // stale non-active status records and leftover OSC titles that the exited
                            // program didn't reset.
                            if !prev_was_shell && meta.foreground_is_plain_shell() {
                                meta.statuses.retain(|r| {
                                    matches!(r.state.as_str(), "working" | "blocked")
                                });
                                if !meta.title.is_empty()
                                    && (title_belongs_to_exited_agent(&meta.title)
                                        || title_matches_exited_program(
                                            &meta.title,
                                            &prev_prog,
                                            &prev_disp,
                                        ))
                                {
                                    meta.title.clear();
                                }
                            }
                            meta.last_activity_ms = meta.last_activity_ms.max(now);
                            changed = true;
                        }
                    }
                    "child_exited" => {
                        if !meta.exited {
                            meta.exited = true;
                            changed = true;
                        }
                    }
                    "program_status_changed" => {
                        if let Some(rec_v) = data.get("record") {
                            if let Ok(mut rec) = serde_json::from_value::<ProgramStatus>(rec_v.clone()) {
                                let id = rec.id.clone();
                                let ts = parse_rfc3339_ms(&rec.updated_at).unwrap_or(now);
                                meta.last_activity_ms = ts;
                                if rec.state == "done" {
                                    let fp = done_status_fingerprint(&rec);
                                    if meta.seen_done.get(&id).map(String::as_str) == Some(fp.as_str()) {
                                        rec.state = "idle".to_string();
                                    }
                                } else {
                                    meta.seen_done.remove(&id);
                                }
                                let urgent = matches!(rec.state.as_str(), "blocked" | "error" | "done");
                                meta.statuses.retain(|r| r.id != id);
                                meta.statuses.push(rec);
                                meta.statuses.sort_by(|a, b| a.id.cmp(&b.id));
                                if urgent {
                                    meta.unseen = true;
                                }
                                changed = true;
                            }
                        }
                    }
                    "program_status_removed" => {
                        if let Some(arr) = data.get("ids").and_then(|v| v.as_array()) {
                            let gone: HashSet<String> =
                                arr.iter().filter_map(|v| v.as_str().map(String::from)).collect();
                            let before = meta.statuses.len();
                            meta.statuses.retain(|r| {
                                let key = r.id.as_deref().unwrap_or("");
                                !gone.contains(key)
                            });
                            meta.seen_done
                                .retain(|k, _| !gone.contains(k.as_deref().unwrap_or("")));
                            if meta.statuses.len() != before {
                                changed = true;
                            }
                        }
                    }
                    "bell" | "desktop_notification" => {
                        meta.unseen = true;
                        if meta.statuses.is_empty() {
                            meta.last_activity_ms = now;
                        }
                        changed = true;
                    }
                    _ => {}
                }
            }
        }
        if changed {
            self.notify_ui();
        }
        if let Some(cwd) = probed_pwd {
            self.schedule_git_probe(host_id, &cwd, false);
        }
    }

    fn spawn_probe_shell_catalog(self: &Arc<Self>, host_id: String) {
        let b = self.clone();
        self.rt.spawn(async move {
            let snap = b
                .snapshots()
                .into_iter()
                .find(|h| h.config.id == host_id);
            let Some(snap) = snap else { return };
            let url = snap.active_transport_url();
            let transport_url = snap.active_transport_url();
            let backend = snap.config.backend;
            let sample_block = snap
                .views
                .iter()
                .find_map(|(sid, view)| {
                    view.windows
                        .first()
                        .and_then(|w| w.terminal_blocks().first().copied())
                        .map(|blk| (sid.clone(), blk.block_id.clone()))
                });

            let catalog = if url.starts_with("local://") {
                probe_local_shells().await
            } else if backend == HostBackend::HerdrCore {
                if let Some(rt) = b.herdr_for(&host_id).await {
                    if let Some(c) = rt.client.lock().await.clone() {
                        probe_remote_shells_via_herdr(&c).await
                    } else {
                        HostShellCatalog::default()
                    }
                } else {
                    HostShellCatalog::default()
                }
            } else if let Some(ssh_target) = transport_url.strip_prefix("ssh://") {
                probe_remote_shells_via_ssh(ssh_target).await
            } else if let Some(c) = b.client_for(&host_id).await {
                probe_remote_shells_via_rex_http(&c, sample_block).await
            } else {
                HostShellCatalog::default()
            };

            if !catalog.profiles.is_empty() || catalog.probed {
                b.update_host(&host_id, |h| {
                    h.shell_catalog = catalog;
                });
            }
        });
    }

    fn spawn_refresh_clients(self: &Arc<Self>, host_id: String, client: ControlClient) {
        let b = self.clone();
        self.rt.spawn(async move {
            if let Ok(list) = client.call_as::<ClientListResult>("client.list", None).await {
                let map: HashMap<String, PeerClientInfo> = list
                    .clients
                    .into_iter()
                    .map(|rec| {
                        let id = rec.client_id.clone();
                        (id, PeerClientInfo::from_record(rec))
                    })
                    .collect();
                b.update_host(&host_id, |h| {
                    h.clients = map;
                });
            }
        });
    }

    fn spawn_refresh_meta(
        self: &Arc<Self>,
        host_id: String,
        client: ControlClient,
        view: SessionView,
        all: bool,
    ) {
        let Some(sid) = view.session_id.clone() else { return };
        let existing: HashSet<String> = self
            .snapshots()
            .into_iter()
            .find(|h| h.config.id == host_id)
            .map(|h| h.blocks.keys().cloned().collect())
            .unwrap_or_default();

        let bids: Vec<String> = view
            .windows
            .iter()
            .flat_map(|w| w.terminal_blocks())
            .map(|b| b.block_id.clone())
            .filter(|id| all || !existing.contains(id))
            .collect();
        if bids.is_empty() {
            return;
        }
        let b = self.clone();
        self.rt.spawn(async move {
            let theme = b.current_theme_spec();
            let theme_args = json!({
                "foreground": theme.fg_hex(),
                "background": theme.bg_hex(),
                "cursor": theme.cursor_hex(),
                "scheme": theme.scheme(),
            });
            for bid in bids {
                let payload = json!({ "session_id": sid, "block_id": bid });
                let theme_payload = json!({
                    "session_id": sid,
                    "block_id": bid,
                    "args": theme_args,
                });
                let m_title = format!("{TERMINAL_CREATOR}.title");
                let m_pwd = format!("{TERMINAL_CREATOR}.pwd");
                let m_proc = format!("{TERMINAL_CREATOR}.process");
                let m_status = format!("{TERMINAL_CREATOR}.program_status");
                let m_theme = format!("{TERMINAL_CREATOR}.set_theme");
                client.call_no_wait(&m_theme, Some(theme_payload));
                let (title_r, pwd_r, proc_r, st_r) = tokio::join!(
                    client.call_as::<TitleResult>(&m_title, Some(payload.clone())),
                    client.call_as::<PwdResult>(&m_pwd, Some(payload.clone())),
                    client.call_as::<ProcessResult>(&m_proc, Some(payload.clone())),
                    client.call_as::<ProgramStatusList>(&m_status, Some(payload)),
                );
                let mut probed_pwd: Option<String> = None;
                b.update_host(&host_id, |h| {
                    let meta = h.blocks.entry(bid.clone()).or_insert_with(|| BlockMeta {
                        session_id: sid.clone(),
                        ..Default::default()
                    });
                    if let Ok(t) = title_r {
                        meta.title = t.title;
                    }
                    if let Ok(p) = pwd_r {
                        probed_pwd = p.pwd.as_deref().and_then(normalize_pwd_path);
                        meta.pwd = p.pwd;
                    }
                    if let Ok(pr) = proc_r {
                        let proc_cwd = pr
                            .foreground
                            .as_ref()
                            .and_then(|f| f.cwd.as_deref())
                            .or_else(|| pr.child.as_ref().and_then(|c| c.cwd.as_deref()))
                            .and_then(normalize_pwd_path);
                        if probed_pwd.is_none() {
                            if let Some(ref c) = proc_cwd {
                                probed_pwd = Some(c.clone());
                                if meta.pwd.as_deref().is_none_or(|s| s.trim().is_empty()) {
                                    meta.pwd = Some(c.clone());
                                }
                            }
                        }
                        meta.foreground_pid = pr
                            .foreground
                            .as_ref()
                            .map(|f| f.pid)
                            .filter(|&p| p > 0);
                        meta.ancestor_pids = pr
                            .ancestors
                            .iter()
                            .map(|a| a.pid)
                            .filter(|&p| p > 0)
                            .collect();
                        meta.ancestor_names = pr
                            .ancestors
                            .iter()
                            .map(|a| a.name.clone())
                            .filter(|n| !n.trim().is_empty())
                            .collect();
                        meta.process = pr.foreground.as_ref().map(|f| f.name.clone());
                        meta.invoked_path = pr.foreground.as_ref().and_then(|f| f.invoked_path.clone());
                        meta.argv0 = pr.foreground.as_ref().and_then(|f| f.argv0.clone());
                        meta.script = pr.foreground.and_then(|f| f.script);
                    }
                    if let Ok(st) = st_r {
                        let newest = st
                            .records
                            .iter()
                            .filter_map(|r| parse_rfc3339_ms(&r.updated_at))
                            .max()
                            .unwrap_or(0);
                        if newest > 0 {
                            meta.last_activity_ms = newest;
                        }
                        meta.statuses = st.records;
                        meta.prune_dead_owner_statuses();
                        meta.apply_seen_done_mask();
                    }
                });
                if let Some(cwd) = probed_pwd {
                    b.schedule_git_probe(&host_id, &cwd, false);
                }
            }
        });
    }

    fn spawn_herdr_host_loop(self: &Arc<Self>, config: HostConfig) {
        let b = self.clone();
        let host_id = config.id.clone();
        let candidates = config.all_transport_urls();
        let (cancel_tx, mut cancel_rx) = watch::channel(false);
        let (reconnect_tx, mut reconnect_rx) = mpsc::unbounded_channel();

        let enable_remote_doc = !host_id.starts_with("test-");
        let runtime = Arc::new(HerdrHostRuntime {
            client: Arc::new(Mutex::new(None)),
            layout: Arc::new(Mutex::new(HerdrHostLayout::load_for_host(&host_id))),
            terminals: Arc::new(Mutex::new(HashMap::new())),
            attached_channels: Arc::new(Mutex::new(HashMap::new())),
            pending_creates: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            herdr_app_doc: Arc::new(Mutex::new(None)),
            herdr_app_version: Arc::new(Mutex::new(0)),
            sheprd_doc: Arc::new(Mutex::new(None)),
            sheprd_version: Arc::new(Mutex::new(0)),
            retty_doc_name: RETTY_LAYOUT_DOC_NAME.to_string(),
            retty_version: Arc::new(Mutex::new(0)),
            doc_supported: Arc::new(std::sync::atomic::AtomicBool::new(enable_remote_doc)),
            doc_lock: Arc::new(Mutex::new(())),
        });

        let rh = self.running_hosts.clone();
        let rt_for_map = runtime.clone();
        let hid_map = host_id.clone();
        self.rt.spawn(async move {
            rh.lock().await.insert(
                hid_map,
                RunningHost {
                    driver: HostDriver::Herdr(rt_for_map),
                    cancel: cancel_tx,
                    reconnect_tx,
                },
            );

            let mut url_idx = 0usize;
            let mut attempts = 0u32;
            let mut pass_failures = 0usize;
            loop {
                if *cancel_rx.borrow() {
                    break;
                }
                let (url, is_backup) = candidates[url_idx % candidates.len()].clone();
                b.update_host(&host_id, |h| {
                    h.status = ConnStatus::Connecting;
                    h.active_url = url.clone();
                    h.using_backup = is_backup;
                });

                let connect_res = if candidates.len() > 1 {
                    match tokio::time::timeout(Duration::from_secs(12), HerdrClient::connect(&url)).await {
                        Ok(r) => r,
                        Err(_) => Err(anyhow::anyhow!("connection timed out ({url})")),
                    }
                } else {
                    HerdrClient::connect(&url).await
                };

                match connect_res {
                    Ok(client) => {
                        *runtime.client.lock().await = Some(client.clone());
                        match client.subscribe().await {
                            Ok((sub, mut ev_rx)) => {
                                {
                                    let mut map = runtime.terminals.lock().await;
                                    map.clear();
                                    for t in sub.terminals {
                                        if t.is_local_live() {
                                            map.insert(t.address.clone(), t);
                                        }
                                    }
                                }
                                let seeded_needed =
                                    b.init_herdr_layout_from_server(&host_id, &client, &runtime).await;
                                let init_targets = if seeded_needed {
                                    HerdrSyncTargets::retty_only()
                                } else {
                                    HerdrSyncTargets::none()
                                };
                                b.sync_herdr_snapshot_with_targets(
                                    &host_id,
                                    &runtime,
                                    true,
                                    init_targets,
                                    &HashSet::new(),
                                )
                                .await;
                                b.spawn_probe_shell_catalog(host_id.clone());

                                loop {
                                    tokio::select! {
                                        _ = cancel_rx.changed() => {
                                            *runtime.client.lock().await = None;
                                            runtime.attached_channels.lock().await.clear();
                                            return;
                                        }
                                        Some(()) = reconnect_rx.recv() => {
                                            break;
                                        }
                                        ev = ev_rx.recv() => {
                                            match ev {
                                                Some(msg) => {
                                                    b.apply_herdr_event(&host_id, &runtime, msg).await;
                                                }
                                                None => break,
                                            }
                                        }
                                    }
                                }
                            }
                            Err(e) => {
                                b.update_host(&host_id, |h| {
                                    h.status = ConnStatus::Offline;
                                    h.error = Some(e.to_string());
                                });
                            }
                        }
                        *runtime.client.lock().await = None;
                        runtime.attached_channels.lock().await.clear();
                        url_idx = 0;
                        pass_failures = 0;
                        attempts = 0;
                    }
                    Err(e) => {
                        pass_failures = pass_failures.saturating_add(1);
                        if candidates.len() > 1 {
                            url_idx = (url_idx + 1) % candidates.len();
                        }
                        b.update_host(&host_id, |h| {
                            h.status = ConnStatus::Offline;
                            h.error = Some(e.to_string());
                        });
                    }
                }

                let wait = if candidates.len() > 1 && pass_failures > 0 && pass_failures < candidates.len() {
                    Duration::from_millis(300)
                } else {
                    if pass_failures >= candidates.len() {
                        pass_failures = 0;
                    }
                    let d = Duration::from_millis((500u64 << attempts.min(5)).min(15_000));
                    attempts = attempts.saturating_add(1);
                    d
                };
                tokio::select! {
                    _ = sleep(wait) => {}
                    Some(()) = reconnect_rx.recv() => {
                        url_idx = 0;
                        pass_failures = 0;
                        attempts = 0;
                    }
                    _ = cancel_rx.changed() => break,
                }
            }
        });
    }

    /// Fetch `sheprd.spaces`, `herdr-app`, and `retty-layout` documents from `herdr-core` on
    /// initial connect and merge them into Retty's unified `HerdrHostLayout` preserving each
    /// session's originating protocol (`Sheprd` vs `HerdrApp` vs `RettyFallback`).
    /// Returns `true` only if NO layout doc exists on the server yet so Retty seeds `retty-layout`.
    async fn init_herdr_layout_from_server(
        &self,
        host_id: &str,
        client: &HerdrClient,
        runtime: &Arc<HerdrHostRuntime>,
    ) -> bool {
        if !runtime.doc_supported.load(std::sync::atomic::Ordering::Relaxed) {
            return false;
        }
        let _guard = runtime.doc_lock.lock().await;

        let mut any_rpc_ok = false;
        let mut any_doc_present = false;

        // 1. Read `sheprd.spaces`
        match client.doc_get(SHEPRD_SPACES_DOC_NAME).await {
            Ok((ver, maybe_val)) => {
                any_rpc_ok = true;
                *runtime.sheprd_version.lock().await = ver;
                if let Some(val) = maybe_val {
                    any_doc_present = true;
                    match serde_json::from_value::<SheprdSpacesDoc>(val) {
                        Ok(doc) => *runtime.sheprd_doc.lock().await = Some(doc),
                        Err(err) => {
                            eprintln!("herdr-core: could not parse `{SHEPRD_SPACES_DOC_NAME}`: {err}");
                        }
                    }
                } else {
                    *runtime.sheprd_doc.lock().await = None;
                }
            }
            Err(_) => {}
        }

        // 2. Read official `herdr-app`
        match client.doc_get(HERDR_APP_DOC_NAME).await {
            Ok((ver, maybe_val)) => {
                any_rpc_ok = true;
                *runtime.herdr_app_version.lock().await = ver;
                if let Some(val) = maybe_val {
                    any_doc_present = true;
                    match serde_json::from_value::<HerdrAppDoc>(val) {
                        Ok(doc) => *runtime.herdr_app_doc.lock().await = Some(doc),
                        Err(err) => {
                            eprintln!("herdr-core: could not parse `{HERDR_APP_DOC_NAME}`: {err}");
                        }
                    }
                } else {
                    *runtime.herdr_app_doc.lock().await = None;
                }
            }
            Err(_) => {}
        }

        // 3. Read Retty sidecar `retty-layout`
        let mut base_retty: Option<HerdrHostLayout> = None;
        match client.doc_get(&runtime.retty_doc_name).await {
            Ok((ver, maybe_val)) => {
                any_rpc_ok = true;
                *runtime.retty_version.lock().await = ver;
                if let Some(val) = maybe_val {
                    any_doc_present = true;
                    if let Ok(remote_layout) = serde_json::from_value::<HerdrHostLayout>(val) {
                        base_retty = Some(remote_layout);
                    }
                }
            }
            Err(_) => {}
        }

        if !any_rpc_ok {
            // Older herdr-core without `doc.get` support: fall back to local layout file only.
            runtime
                .doc_supported
                .store(false, std::sync::atomic::Ordering::Relaxed);
            return false;
        }

        let live_terms: Vec<HcTerminal> = {
            let map = runtime.terminals.lock().await;
            let mut list: Vec<HcTerminal> = map.values().filter(|t| t.is_local_live()).cloned().collect();
            list.sort_by(|a, b| sort_herdr_addr(&a.address, &b.address));
            list
        };
        let sheprd_snap = runtime.sheprd_doc.lock().await.clone();
        let ha_snap = runtime.herdr_app_doc.lock().await.clone();
        {
            let mut layout = runtime.layout.lock().await;
            let prev = base_retty.as_ref().unwrap_or(&*layout);
            let merged = merge_herdr_docs(sheprd_snap.as_ref(), ha_snap.as_ref(), prev, &live_terms);
            *layout = merged.clone();
            merged.save_for_host(host_id);
        }

        !any_doc_present
    }

    /// Pull updated `sheprd.spaces`, `herdr-app`, and/or `retty-layout` documents from `herdr-core`
    /// (triggered by a remote `"doc"` event, `"missed"` resync, or deferred `"created"` sync)
    /// and re-merge them into Retty's unified layout if any server version advanced.
    async fn pull_herdr_docs_from_server(
        &self,
        host_id: &str,
        runtime: &Arc<HerdrHostRuntime>,
        doc_filter: Option<&str>,
        event_version: Option<u64>,
    ) -> bool {
        if !runtime.doc_supported.load(std::sync::atomic::Ordering::Relaxed) {
            return false;
        }
        let client = match runtime.client.lock().await.clone() {
            Some(c) => c,
            None => return false,
        };
        let _guard = runtime.doc_lock.lock().await;

        let mut updated = false;
        let mut remote_retty: Option<HerdrHostLayout> = None;

        // 1. `sheprd.spaces`
        if doc_filter.is_none() || doc_filter == Some(SHEPRD_SPACES_DOC_NAME) {
            let cur_ver = *runtime.sheprd_version.lock().await;
            let should_fetch = match (doc_filter, event_version) {
                (Some(_), Some(ev)) => ev > cur_ver,
                _ => true,
            };
            if should_fetch {
                if let Ok((ver, maybe_val)) = client.doc_get(SHEPRD_SPACES_DOC_NAME).await {
                    if ver > cur_ver {
                        *runtime.sheprd_version.lock().await = ver;
                        match maybe_val {
                            Some(val) => {
                                if let Ok(doc) = serde_json::from_value::<SheprdSpacesDoc>(val) {
                                    *runtime.sheprd_doc.lock().await = Some(doc);
                                    updated = true;
                                }
                            }
                            None => {
                                *runtime.sheprd_doc.lock().await = None;
                                updated = true;
                            }
                        }
                    }
                }
            }
        }

        // 2. `herdr-app`
        if doc_filter.is_none() || doc_filter == Some(HERDR_APP_DOC_NAME) {
            let cur_ver = *runtime.herdr_app_version.lock().await;
            let should_fetch = match (doc_filter, event_version) {
                (Some(_), Some(ev)) => ev > cur_ver,
                _ => true,
            };
            if should_fetch {
                if let Ok((ver, maybe_val)) = client.doc_get(HERDR_APP_DOC_NAME).await {
                    if ver > cur_ver {
                        *runtime.herdr_app_version.lock().await = ver;
                        match maybe_val {
                            Some(val) => {
                                if let Ok(doc) = serde_json::from_value::<HerdrAppDoc>(val) {
                                    *runtime.herdr_app_doc.lock().await = Some(doc);
                                    updated = true;
                                }
                            }
                            None => {
                                *runtime.herdr_app_doc.lock().await = None;
                                updated = true;
                            }
                        }
                    }
                }
            }
        }

        // 3. `retty-layout`
        if doc_filter.is_none() || doc_filter == Some(runtime.retty_doc_name.as_str()) {
            let cur_ver = *runtime.retty_version.lock().await;
            let should_fetch = match (doc_filter, event_version) {
                (Some(_), Some(ev)) => ev > cur_ver,
                _ => true,
            };
            if should_fetch {
                if let Ok((ver, maybe_val)) = client.doc_get(&runtime.retty_doc_name).await {
                    if ver > cur_ver {
                        *runtime.retty_version.lock().await = ver;
                        if let Some(val) = maybe_val {
                            if let Ok(rl) = serde_json::from_value::<HerdrHostLayout>(val) {
                                remote_retty = Some(rl);
                                updated = true;
                            }
                        }
                    }
                }
            }
        }

        if updated {
            let live_terms: Vec<HcTerminal> = {
                let map = runtime.terminals.lock().await;
                let mut list: Vec<HcTerminal> = map.values().filter(|t| t.is_local_live()).cloned().collect();
                list.sort_by(|a, b| sort_herdr_addr(&a.address, &b.address));
                list
            };
            let sheprd_snap = runtime.sheprd_doc.lock().await.clone();
            let ha_snap = runtime.herdr_app_doc.lock().await.clone();
            let mut layout = runtime.layout.lock().await;
            let base = remote_retty.as_ref().unwrap_or(&*layout);
            let merged = merge_herdr_docs(sheprd_snap.as_ref(), ha_snap.as_ref(), base, &live_terms);
            *layout = merged.clone();
            merged.save_for_host(host_id);
        }

        updated
    }

    /// Push targeted layout updates to `herdr-app`, `sheprd.spaces`, and/or `retty-layout`
    /// based on which session protocol(s) were modified (CAS with conflict re-read & retry).
    async fn push_herdr_docs_to_server(
        &self,
        runtime: &Arc<HerdrHostRuntime>,
        layout: &HerdrHostLayout,
        targets: HerdrSyncTargets,
        removed_sessions: &HashSet<String>,
    ) {
        if !targets.any() || !runtime.doc_supported.load(std::sync::atomic::Ordering::Relaxed) {
            return;
        }
        let client = match runtime.client.lock().await.clone() {
            Some(c) => c,
            None => return,
        };
        let live_terms: HashMap<String, HcTerminal> = runtime.terminals.lock().await.clone();
        let _guard = runtime.doc_lock.lock().await;

        // 1. Write official `herdr-app` doc (default for Retty-created & `herdr-app`-origin sessions)
        if targets.herdr_app {
            let mut cur_ver = *runtime.herdr_app_version.lock().await;
            let mut base = runtime.herdr_app_doc.lock().await.clone();
            for attempt in 0..4 {
                let next_doc =
                    apply_layout_to_herdr_app_doc(base.as_ref(), layout, &live_terms, removed_sessions);
                let Ok(val) = serde_json::to_value(&next_doc) else {
                    break;
                };
                match client.doc_set(HERDR_APP_DOC_NAME, cur_ver, val).await {
                    Ok(new_ver) => {
                        *runtime.herdr_app_version.lock().await = new_ver;
                        *runtime.herdr_app_doc.lock().await = Some(next_doc);
                        break;
                    }
                    Err(err)
                        if attempt < 3
                            && err.to_string().to_ascii_lowercase().contains("conflict") =>
                    {
                        match client.doc_get(HERDR_APP_DOC_NAME).await {
                            Ok((latest_ver, latest_val)) => {
                                cur_ver = latest_ver;
                                base = latest_val
                                    .and_then(|v| serde_json::from_value::<HerdrAppDoc>(v).ok());
                                *runtime.herdr_app_version.lock().await = cur_ver;
                                *runtime.herdr_app_doc.lock().await = base.clone();
                            }
                            Err(e) => {
                                eprintln!("herdr-core: doc.get `{HERDR_APP_DOC_NAME}` retry failed: {e}");
                                break;
                            }
                        }
                    }
                    Err(err) => {
                        eprintln!("herdr-core: doc.set `{HERDR_APP_DOC_NAME}` failed: {err}");
                        break;
                    }
                }
            }
        }

        // 2. Write Sheprd `sheprd.spaces` doc (ONLY when editing sessions initially created by Sheprd)
        if targets.sheprd {
            let mut cur_ver = *runtime.sheprd_version.lock().await;
            let mut base = runtime.sheprd_doc.lock().await.clone();
            for attempt in 0..4 {
                let next_doc =
                    apply_layout_to_sheprd_doc(base.as_ref(), layout, &live_terms, removed_sessions);
                let Ok(val) = serde_json::to_value(&next_doc) else {
                    break;
                };
                match client.doc_set(SHEPRD_SPACES_DOC_NAME, cur_ver, val).await {
                    Ok(new_ver) => {
                        *runtime.sheprd_version.lock().await = new_ver;
                        *runtime.sheprd_doc.lock().await = Some(next_doc);
                        break;
                    }
                    Err(err)
                        if attempt < 3
                            && err.to_string().to_ascii_lowercase().contains("conflict") =>
                    {
                        match client.doc_get(SHEPRD_SPACES_DOC_NAME).await {
                            Ok((latest_ver, latest_val)) => {
                                cur_ver = latest_ver;
                                base = latest_val.and_then(|v| {
                                    serde_json::from_value::<SheprdSpacesDoc>(v).ok()
                                });
                                *runtime.sheprd_version.lock().await = cur_ver;
                                *runtime.sheprd_doc.lock().await = base.clone();
                            }
                            Err(e) => {
                                eprintln!("herdr-core: doc.get `{SHEPRD_SPACES_DOC_NAME}` retry failed: {e}");
                                break;
                            }
                        }
                    }
                    Err(err) => {
                        eprintln!("herdr-core: doc.set `{SHEPRD_SPACES_DOC_NAME}` failed: {err}");
                        break;
                    }
                }
            }
        }

        // 3. Write Retty sidecar `retty-layout` (peer owners, floats, custom block labels, legacy sessions)
        if targets.retty_meta {
            let Ok(val) = serde_json::to_value(layout) else {
                return;
            };
            let mut cur_ver = *runtime.retty_version.lock().await;
            for attempt in 0..4 {
                match client
                    .doc_set(&runtime.retty_doc_name, cur_ver, val.clone())
                    .await
                {
                    Ok(new_ver) => {
                        *runtime.retty_version.lock().await = new_ver;
                        break;
                    }
                    Err(err)
                        if attempt < 3
                            && err.to_string().to_ascii_lowercase().contains("conflict") =>
                    {
                        if let Ok((latest_ver, _)) = client.doc_get(&runtime.retty_doc_name).await {
                            cur_ver = latest_ver;
                            *runtime.retty_version.lock().await = cur_ver;
                        } else {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
        }
    }

    /// Update `herdr-app`-compatible `where` (and optional initial `herdr.seen=0`) terminal labels
    /// for a terminal belonging to a `HerdrApp` session.
    async fn sync_herdr_where_labels_for_session(
        &self,
        runtime: &Arc<HerdrHostRuntime>,
        session_id: &str,
        only_block: Option<&str>,
        init_seen_zero: bool,
    ) {
        let Some(client) = runtime.client.lock().await.clone() else {
            return;
        };
        let updates: Vec<(String, String)> = {
            let layout = runtime.layout.lock().await;
            let Some(sess) = layout.sessions.iter().find(|s| s.session_id == session_id) else {
                return;
            };
            if sess.origin != HerdrSessionOrigin::HerdrApp {
                return;
            }
            let mut list = Vec::new();
            for (idx, win) in sess.windows.iter().enumerate() {
                let place = format_herdr_where_label(&sess.label, win.label.as_deref(), idx);
                for (bid, _) in win.layout.leaves() {
                    if only_block.is_none_or(|b| b == bid) {
                        list.push((bid, place.clone()));
                    }
                }
            }
            list
        };
        for (bid, place) in updates {
            let mut labels = HashMap::new();
            labels.insert("where".to_string(), place.clone());
            if init_seen_zero {
                labels.insert("herdr.seen".to_string(), "0".to_string());
            }
            {
                let mut terms = runtime.terminals.lock().await;
                if let Some(t) = terms.get_mut(&bid) {
                    t.labels.insert("where".to_string(), place);
                    if init_seen_zero {
                        t.labels.insert("herdr.seen".to_string(), "0".to_string());
                    }
                }
            }
            let _ = client.set_terminal_labels(&bid, labels).await;
        }
    }

    async fn apply_herdr_event(
        self: &Arc<Self>,
        host_id: &str,
        runtime: &Arc<HerdrHostRuntime>,
        msg: HcEventMsg,
    ) {
        let mut dirty = false;
        let mut layout_changed = false;
        let mut defer_created_sync = false;
        let mut newly_unseen: Option<String> = None;
        let mut finished_addr: Option<(String, bool)> = None;
        match msg {
            HcEventMsg::Heartbeat => return,
            HcEventMsg::Missed { terminals, .. } => {
                {
                    let mut map = runtime.terminals.lock().await;
                    map.clear();
                    for t in terminals {
                        if t.is_local_live() {
                            map.insert(t.address.clone(), t);
                        }
                    }
                }
                let _ = self
                    .pull_herdr_docs_from_server(host_id, runtime, None, None)
                    .await;
                dirty = true;
                layout_changed = true;
            }
            HcEventMsg::Event {
                event_type,
                terminal,
                data,
                ..
            } => {
                if event_type == "doc" {
                    let ev_name = data.get("name").and_then(|v| v.as_str());
                    let is_tracked = matches!(
                        ev_name,
                        None
                            | Some(HERDR_APP_DOC_NAME)
                            | Some(SHEPRD_SPACES_DOC_NAME)
                    ) || ev_name == Some(runtime.retty_doc_name.as_str());
                    if is_tracked {
                        let ev_ver = data.get("version").and_then(|v| v.as_u64());
                        if self
                            .pull_herdr_docs_from_server(host_id, runtime, ev_name, ev_ver)
                            .await
                        {
                            self.sync_herdr_snapshot_with_targets(
                                host_id,
                                runtime,
                                true,
                                HerdrSyncTargets::none(),
                                &HashSet::new(),
                            )
                            .await;
                        }
                    }
                    return;
                }
                let mut map = runtime.terminals.lock().await;
                match event_type.as_str() {
                    "created" => {
                        if let Ok(t) = serde_json::from_value::<HcTerminal>(data) {
                            if t.is_local_live() {
                                map.insert(t.address.clone(), t);
                                if runtime.doc_supported.load(std::sync::atomic::Ordering::Relaxed)
                                    && runtime
                                        .pending_creates
                                        .load(std::sync::atomic::Ordering::SeqCst)
                                        == 0
                                {
                                    // Another Retty client may have just created this terminal for a new
                                    // Session / Tab / Split and is about to emit its `"doc"` layout update
                                    // milliseconds later. Defer fallback reconcile briefly so we never
                                    // flash a ghost tab in `Default` before adopting the real Session!
                                    defer_created_sync = true;
                                } else {
                                    dirty = true;
                                    layout_changed = true;
                                }
                            }
                        }
                    }
                    "title" => {
                        if let Some(addr) = terminal {
                            if let Some(t) = map.get_mut(&addr) {
                                if let Some(title) = data.get("title").and_then(|v| v.as_str()) {
                                    t.title = title.to_string();
                                    dirty = true;
                                }
                            }
                        }
                    }
                    "foreground" => {
                        if let Some(addr) = terminal {
                            if let Some(t) = map.get_mut(&addr) {
                                if data.is_null() {
                                    t.foreground = None;
                                } else if let Ok(fg) = serde_json::from_value::<HcForeground>(data) {
                                    t.foreground = Some(fg);
                                }
                                dirty = true;
                            }
                        }
                    }
                    "cwd" => {
                        if let Some(addr) = terminal {
                            if let Some(t) = map.get_mut(&addr) {
                                if let Some(cwd) = data.get("cwd").and_then(|v| v.as_str()) {
                                    t.cwd = cwd.to_string();
                                    dirty = true;
                                }
                            }
                        }
                    }
                    "status" => {
                        if let Some(addr) = terminal {
                            if let Some(t) = map.get_mut(&addr) {
                                let record_id = data.get("id").and_then(|v| v.as_str()).map(String::from);
                                let status_val = data.get("status").cloned().unwrap_or(data);
                                if status_val.is_null() {
                                    if let Some(rid) = record_id {
                                        t.records.remove(&rid);
                                    } else {
                                        t.status = None;
                                    }
                                } else if let Ok(st) = serde_json::from_value::<HcStatus>(status_val) {
                                    if matches!(st.state.as_str(), "blocked" | "error" | "done") {
                                        newly_unseen = Some(addr.clone());
                                    }
                                    if let Some(rid) = record_id {
                                        t.records.insert(rid, st);
                                    } else {
                                        t.status = Some(st);
                                    }
                                }
                                t.status_ms = Some(now_epoch_ms());
                                dirty = true;
                            }
                        }
                    }
                    "size" => {
                        if let Some(addr) = terminal {
                            if let Some(t) = map.get_mut(&addr) {
                                if let Some(c) = data.get("cols").and_then(|v| v.as_u64()) {
                                    t.cols = c as u16;
                                }
                                if let Some(r) = data.get("rows").and_then(|v| v.as_u64()) {
                                    t.rows = r as u16;
                                }
                                dirty = true;
                            }
                        }
                    }
                    "turn" => {
                        if let Some(addr) = terminal {
                            if let Some(t) = map.get_mut(&addr) {
                                if let Some(turn) = data.get("turn").and_then(|v| v.as_u64()) {
                                    t.turn = turn;
                                    if t.herdr_seen_turn().is_some_and(|seen| turn > seen) {
                                        newly_unseen = Some(addr.clone());
                                    }
                                    dirty = true;
                                }
                            }
                        }
                    }
                    "labels" => {
                        if let Some(addr) = terminal {
                            if let Some(t) = map.get_mut(&addr) {
                                let obj = data
                                    .get("labels")
                                    .and_then(|v| v.as_object())
                                    .or_else(|| data.as_object());
                                if let Some(obj) = obj {
                                    let mut next = HashMap::new();
                                    for (k, v) in obj {
                                        if let Some(s) = v.as_str() {
                                            next.insert(k.clone(), s.to_string());
                                        }
                                    }
                                    let had_space = t.labels.get("herdr.space").cloned();
                                    let now_space = next.get("herdr.space").cloned();
                                    t.labels = next;
                                    if had_space != now_space {
                                        layout_changed = true;
                                    }
                                    dirty = true;
                                }
                            }
                        }
                    }
                    "finished" | "removed" => {
                        if let Some(addr) = terminal {
                            let was_finished = event_type == "finished";
                            if map.remove(&addr).is_some() {
                                finished_addr = Some((addr, was_finished));
                                dirty = true;
                                layout_changed = true;
                            }
                        }
                    }
                    "restarted" => {
                        if let Some(addr) = terminal {
                            if let Ok(t) = serde_json::from_value::<HcTerminal>(data) {
                                if t.is_local_live() {
                                    map.insert(addr, t);
                                    dirty = true;
                                    layout_changed = true;
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        if defer_created_sync {
            let b = self.clone();
            let hid = host_id.to_string();
            let rt = runtime.clone();
            tokio::spawn(async move {
                sleep(Duration::from_millis(160)).await;
                let _ = b.pull_herdr_docs_from_server(&hid, &rt, None, None).await;
                b.sync_herdr_snapshot_with_targets(
                    &hid,
                    &rt,
                    true,
                    HerdrSyncTargets::none(),
                    &HashSet::new(),
                )
                .await;
            });
            return;
        }
        if dirty {
            // If a terminal owned/attached by this Retty client exited naturally (e.g. user typed
            // `exit` or `Ctrl+D`), also remove it from its originating shared doc (`sheprd.spaces`
            // or `herdr-app`) and clean up the finished terminal so Sheprd/Herdr stay in sync.
            let mut targets = HerdrSyncTargets::none();
            let mut removed_sessions = HashSet::new();
            if let Some((addr, was_finished)) = finished_addr {
                let is_attached = runtime.attached_channels.lock().await.contains_key(&addr);
                let local_peer = local_peer_summary();
                let owned_here = {
                    let mut layout = runtime.layout.lock().await;
                    let owner_matches = layout
                        .block_owners
                        .get(&addr)
                        .map(String::as_str)
                        == Some(local_peer.as_str());
                    if is_attached || owner_matches {
                        if let Some((sid, origin)) = layout.session_and_origin_of_block(&addr) {
                            layout.remove_block(&addr);
                            if !layout.sessions.iter().any(|s| s.session_id == sid) {
                                removed_sessions.insert(sid);
                            }
                            targets = HerdrSyncTargets::for_origin(origin, true);
                            true
                        } else {
                            false
                        }
                    } else {
                        false
                    }
                };
                if owned_here && was_finished {
                    if let Some(c) = runtime.client.lock().await.clone() {
                        c.rm_finished(&addr).await;
                    }
                }
            }
            self.sync_herdr_snapshot_with_targets(
                host_id,
                runtime,
                layout_changed,
                targets,
                &removed_sessions,
            )
            .await;
            if let Some(addr) = newly_unseen {
                self.update_host(host_id, |h| {
                    if let Some(meta) = h.blocks.get_mut(&addr) {
                        meta.unseen = true;
                    }
                });
            }
        }
    }

    async fn sync_herdr_snapshot(
        &self,
        host_id: &str,
        runtime: &Arc<HerdrHostRuntime>,
        persist_layout: bool,
    ) {
        let targets = if persist_layout {
            HerdrSyncTargets::retty_only()
        } else {
            HerdrSyncTargets::none()
        };
        self.sync_herdr_snapshot_with_targets(
            host_id,
            runtime,
            persist_layout,
            targets,
            &HashSet::new(),
        )
        .await;
    }

    async fn sync_herdr_snapshot_with_targets(
        &self,
        host_id: &str,
        runtime: &Arc<HerdrHostRuntime>,
        persist_local: bool,
        targets: HerdrSyncTargets,
        removed_sessions: &HashSet<String>,
    ) {
        let terms_snapshot: Vec<HcTerminal> = {
            let map = runtime.terminals.lock().await;
            let mut list: Vec<HcTerminal> = map.values().filter(|t| t.is_local_live()).cloned().collect();
            list.sort_by(|a, b| sort_herdr_addr(&a.address, &b.address));
            list
        };
        let live_addrs: Vec<String> = terms_snapshot.iter().map(|t| t.address.clone()).collect();
        let term_by_addr: HashMap<&str, &HcTerminal> = terms_snapshot
            .iter()
            .map(|t| (t.address.as_str(), t))
            .collect();

        let defer_reconcile =
            runtime.pending_creates.load(std::sync::atomic::Ordering::SeqCst) > 0;
        let (sessions, views, blocks, layout_to_push) = {
            let mut layout = runtime.layout.lock().await;
            let mut to_push = None;
            if !defer_reconcile {
                layout.reconcile(&live_addrs);
                // Keep unnamed `herdr-app` spaces dynamically named after their live cwd/repo
                for sess in &mut layout.sessions {
                    if sess.origin == HerdrSessionOrigin::HerdrApp && !sess.explicit_name {
                        let first_term = sess
                            .windows
                            .first()
                            .and_then(|w| w.layout.leaves().into_iter().next())
                            .and_then(|(bid, _)| term_by_addr.get(bid.as_str()).copied());
                        sess.label = derive_herdr_space_name(
                            "",
                            sess.folder.as_deref().unwrap_or(""),
                            first_term,
                        );
                    }
                }
                if persist_local {
                    layout.save_for_host(host_id);
                }
                if targets.any() {
                    to_push = Some(layout.clone());
                }
            }
            let (sessions, views) = layout.to_rex_views();
            let mut blocks = HashMap::new();
            for term in &terms_snapshot {
                let sid = layout
                    .session_of_block(&term.address)
                    .unwrap_or_else(|| "hc-default".to_string());
                blocks.insert(term.address.clone(), term.to_block_meta(&sid));
            }
            (sessions, views, blocks, to_push)
        };

        let cached_m = self.cached_metrics_for_host(host_id);
        let mut came_online = false;
        self.update_host(host_id, |h| {
            let mut merged_blocks = blocks;
            for (bid, meta) in &mut merged_blocks {
                let has_shared_seen = term_by_addr
                    .get(bid.as_str())
                    .and_then(|t| t.herdr_seen_turn())
                    .is_some();
                if !has_shared_seen {
                    if let Some(prev) = h.blocks.get(bid) {
                        meta.unseen = prev.unseen;
                    }
                }
            }
            came_online = h.status != ConnStatus::Online;
            h.status = ConnStatus::Online;
            h.error = None;
            if h.metrics.is_none() {
                h.metrics = cached_m.clone();
            }
            h.self_client_id = Some(local_peer_summary());
            h.sessions = sessions;
            h.views = views;
            h.blocks = merged_blocks;
        });
        if came_online
            && self
                .metrics_enabled
                .load(std::sync::atomic::Ordering::Relaxed)
        {
            self.metrics_wake.notify_one();
        }

        for term in &terms_snapshot {
            if let Some(cwd) = term.effective_cwd().and_then(normalize_pwd_path) {
                self.schedule_git_probe(host_id, &cwd, false);
            }
        }

        if let Some(layout_snap) = layout_to_push {
            self.push_herdr_docs_to_server(runtime, &layout_snap, targets, removed_sessions)
                .await;
        }
    }

    fn bump_host_terminals_gen(&self, host_id: &str) {
        if let Ok(map) = self.terminals.lock() {
            for ((hid, _), rt) in map.iter() {
                if hid == host_id {
                    rt.state.bump_stream_gen();
                }
            }
        }
    }

    pub fn terminal_state(&self, host_id: &str, block_id: &str) -> Option<Arc<LiveTerminalState>> {
        self.terminals
            .lock()
            .ok()?
            .get(&(host_id.to_string(), block_id.to_string()))
            .map(|rt| rt.state.clone())
    }

    /// Subscribe to real-time coalesced PTY frame dirty notifications for a single pane.
    /// Used by Agent Chat views to stream live updates immediately on terminal output
    /// instead of relying on blind interval polling.
    pub fn subscribe_pane_dirty(
        self: &Arc<Self>,
        host_id: String,
        block_id: String,
    ) -> async_channel::Receiver<()> {
        let (tx, rx) = async_channel::bounded(4);
        let b = Arc::clone(self);
        self.rt.spawn(async move {
            let mut attached_state: Option<Arc<LiveTerminalState>> = None;
            loop {
                if tx.is_closed() {
                    break;
                }
                let Some(state) = b.terminal_state(&host_id, &block_id) else {
                    tokio::time::sleep(Duration::from_millis(250)).await;
                    continue;
                };
                if attached_state
                    .as_ref()
                    .is_some_and(|prev| Arc::ptr_eq(prev, &state))
                {
                    tokio::time::sleep(Duration::from_millis(250)).await;
                    continue;
                }
                attached_state = Some(state.clone());
                let mut dirty_rx = state.dirty.subscribe();
                loop {
                    if tx.is_closed() {
                        return;
                    }
                    match dirty_rx.changed().await {
                        Ok(()) => {
                            let _ = tx.try_send(());
                        }
                        Err(_) => break,
                    }
                }
            }
        });
        rx
    }

    /// Resolve the best-known working directory for a block (used so new tabs & split panes inherit cwd).
    async fn resolve_block_cwd(
        &self,
        host_id: &str,
        session_id: &str,
        block_id: Option<&str>,
    ) -> Option<String> {
        let bid = block_id.map(String::from).or_else(|| {
            self.snapshots().into_iter().find(|h| h.config.id == host_id).and_then(|h| {
                let v = h.views.get(session_id)?;
                let w = v
                    .active_window_id
                    .as_deref()
                    .and_then(|aid| v.windows.iter().find(|w| w.window_id == aid))
                    .or_else(|| v.windows.first())?;
                representative_block(w, &h.blocks)
            })
        })?;

        // 1. Live herdr-core terminal metadata (foreground process cwd > initial cwd)
        if let Some(rt) = self.herdr_for(host_id).await {
            let terms = rt.terminals.lock().await;
            if let Some(t) = terms.get(&bid) {
                let raw = t
                    .foreground
                    .as_ref()
                    .map(|f| f.cwd.as_str())
                    .filter(|s| !s.trim().is_empty())
                    .or_else(|| (!t.cwd.trim().is_empty()).then_some(t.cwd.as_str()));
                if let Some(p) = raw.and_then(normalize_pwd_path) {
                    return Some(p);
                }
            }
        }

        // 2. Cached BlockMeta pwd from Rex/herdr events
        if let Some(p) = self
            .snapshots()
            .into_iter()
            .find(|h| h.config.id == host_id)
            .and_then(|h| h.blocks.get(&bid).and_then(|m| m.pwd.clone()))
            .and_then(|raw| normalize_pwd_path(&raw))
        {
            return Some(p);
        }

        // 3. Live OSC 7 pwd tracked directly by libghostty-vt
        if let Some(state) = self.terminal_state(host_id, &bid) {
            if let Some(p) = state.pwd().and_then(|raw| normalize_pwd_path(&raw)) {
                return Some(p);
            }
        }

        // 4. Last-resort live query on Rex control API (`pwd` then `process.foreground.cwd`)
        if let Some(c) = self.client_for(host_id).await {
            let payload = json!({ "session_id": session_id, "block_id": bid });
            if let Ok(res) = c
                .call_as::<PwdResult>(&format!("{TERMINAL_CREATOR}.pwd"), Some(payload.clone()))
                .await
            {
                if let Some(p) = res.pwd.as_deref().and_then(normalize_pwd_path) {
                    return Some(p);
                }
            }
            if let Ok(pr) = c
                .call_as::<ProcessResult>(&format!("{TERMINAL_CREATOR}.process"), Some(payload))
                .await
            {
                if let Some(p) = pr
                    .foreground
                    .as_ref()
                    .and_then(|f| f.cwd.as_deref())
                    .and_then(normalize_pwd_path)
                {
                    return Some(p);
                }
            }
        }

        None
    }

    async fn client_for(&self, host_id: &str) -> Option<ControlClient> {
        let guard = self.running_hosts.lock().await;
        let rh = guard.get(host_id)?;
        let HostDriver::Rex(slot) = &rh.driver else {
            return None;
        };
        let c = slot.lock().await.clone();
        c
    }

    async fn herdr_for(&self, host_id: &str) -> Option<Arc<HerdrHostRuntime>> {
        let guard = self.running_hosts.lock().await;
        let rh = guard.get(host_id)?;
        let HostDriver::Herdr(rt) = &rh.driver else {
            return None;
        };
        Some(rt.clone())
    }

    async fn handle_command(self: &Arc<Self>, cmd: HostCommand) {
        match cmd {
            HostCommand::Reconnect { host_id } => {
                if let Some(rh) = self.running_hosts.lock().await.get(&host_id) {
                    let _ = rh.reconnect_tx.send(());
                }
            }
            HostCommand::AddHost { config } => {
                let is_local_hc = config.is_local_herdr_core();
                let key = config.dedupe_key();
                let mut should_spawn = false;
                if let Ok(mut snaps) = self.snapshots.write() {
                    if let Some(existing) = snaps.iter().find(|h| {
                        h.config.id == config.id
                            || (!config.allow_duplicate && h.config.dedupe_key() == key)
                    }) {
                        // Snapshot may already have been pre-inserted synchronously by
                        // `add_host_snapshot_now` with this exact ID — still spawn its runner once.
                        if existing.config.id == config.id {
                            should_spawn = true;
                        }
                    } else {
                        if is_local_hc {
                            let idx = snaps
                                .iter()
                                .position(|h| h.config.is_local_rex())
                                .map(|i| i + 1)
                                .unwrap_or(0);
                            snaps.insert(idx, HostSnapshot::new(config.clone()));
                        } else {
                            snaps.push(HostSnapshot::new(config.clone()));
                        }
                        should_spawn = true;
                    }
                }
                if should_spawn {
                    let already_running = self.running_hosts.lock().await.contains_key(&config.id);
                    if !already_running {
                        crate::ssh::set_host_auth(&config);
                        self.persist_hosts_with_dismissed(if is_local_hc { Some(false) } else { None });
                        self.spawn_host_loop(config);
                        self.notify_ui();
                    }
                }
            }
            HostCommand::UpdateHost { config } => {
                let mut needs_reconnect = false;
                let mut found = false;
                let mut prev_urls: Vec<String> = Vec::new();
                if let Ok(mut snaps) = self.snapshots.write() {
                    if let Some(h) = snaps.iter_mut().find(|h| h.config.id == config.id) {
                        found = true;
                        let conn_changed = h.config.url != config.url
                            || h.config.backup_url != config.backup_url
                            || h.config.backend != config.backend
                            || h.config.jump_host != config.jump_host
                            || h.config.jump_hops != config.jump_hops
                            || h.config.ssh_password != config.ssh_password;
                        if conn_changed {
                            prev_urls.push(h.config.transport_url());
                            if let Some(bu) = h.config.backup_transport_url() {
                                prev_urls.push(bu);
                            }
                            needs_reconnect = true;
                            *h = HostSnapshot::new(config.clone());
                            if let Ok(mut cache) = self.metrics_cache.lock() {
                                cache.remove(&config.id);
                            }
                            if let Ok(mut ticks) = self.metrics_prev_ticks.lock() {
                                ticks.remove(&config.id);
                            }
                        } else {
                            h.config = config.clone();
                        }
                    }
                }
                if found {
                    for old_url in prev_urls {
                        crate::ssh::clear_host_auth(&old_url);
                        crate::ssh::clear_ssh_control_sockets(&old_url);
                        #[cfg(feature = "mobile-ssh")]
                        crate::ssh_russh::clear_pooled_session(&old_url).await;
                    }
                    crate::ssh::set_host_auth(&config);
                    if needs_reconnect {
                        let mut new_urls = vec![config.transport_url()];
                        if let Some(bu) = config.backup_transport_url() {
                            new_urls.push(bu);
                        }
                        for u in new_urls {
                            crate::ssh::clear_ssh_control_sockets(&u);
                            #[cfg(feature = "mobile-ssh")]
                            crate::ssh_russh::clear_pooled_session(&u).await;
                        }
                        if let Some(rh) = self.running_hosts.lock().await.remove(&config.id) {
                            let _ = rh.cancel.send(true);
                        }
                        if let Ok(mut terms) = self.terminals.lock() {
                            let drop_keys: Vec<(String, String)> = terms
                                .keys()
                                .filter(|(hid, _)| hid == &config.id)
                                .cloned()
                                .collect();
                            for k in drop_keys {
                                if let Some(rt) = terms.remove(&k) {
                                    let _ = rt.cancel.send(true);
                                }
                            }
                        }
                        self.spawn_host_loop(config);
                    }
                    self.persist_hosts();
                    self.notify_ui();
                }
            }
            HostCommand::MoveHost { host_id, to_index } => {
                let mut moved = false;
                if let Ok(mut snaps) = self.snapshots.write() {
                    if let Some(from_idx) = snaps.iter().position(|h| h.config.id == host_id) {
                        let dst = to_index.min(snaps.len().saturating_sub(1));
                        if from_idx != dst {
                            let item = snaps.remove(from_idx);
                            snaps.insert(dst, item);
                            moved = true;
                        }
                    }
                }
                if moved {
                    self.persist_hosts();
                    self.notify_ui();
                }
            }
            HostCommand::RemoveHost { host_id } => {
                if let Some(rh) = self.running_hosts.lock().await.remove(&host_id) {
                    let _ = rh.cancel.send(true);
                }
                let mut removed_local_hc = false;
                let mut removed_urls: Vec<String> = Vec::new();
                if let Ok(mut snaps) = self.snapshots.write() {
                    if let Some(h) = snaps.iter().find(|h| h.config.id == host_id) {
                        removed_local_hc = h.config.is_local_herdr_core();
                        removed_urls.push(h.config.transport_url());
                        if let Some(bu) = h.config.backup_transport_url() {
                            removed_urls.push(bu);
                        }
                    }
                    snaps.retain(|h| h.config.id != host_id);
                }
                if let Ok(mut cache) = self.metrics_cache.lock() {
                    cache.remove(&host_id);
                }
                if let Ok(mut ticks) = self.metrics_prev_ticks.lock() {
                    ticks.remove(&host_id);
                }
                for url in removed_urls {
                    crate::ssh::clear_host_auth(&url);
                    crate::ssh::clear_ssh_control_sockets(&url);
                }
                HerdrHostLayout::remove_host(&host_id);
                self.persist_hosts_with_dismissed(if removed_local_hc { Some(true) } else { None });
                self.notify_ui();
            }
            HostCommand::DiscoverRemotes { from_host_id } => {
                if let Ok(mut d) = self.discovering.write() {
                    *d = true;
                }
                self.notify_ui();

                let mut found: Vec<DiscoveredRemote> = Vec::new();
                let snaps = self.snapshots();
                let target_hosts: Vec<HostSnapshot> = snaps
                    .into_iter()
                    .filter(|h| {
                        h.status == ConnStatus::Online
                            && from_host_id.as_deref().is_none_or(|id| h.config.id == id)
                    })
                    .collect();

                for h in target_hosts {
                    // If this source host itself was reached via ssh://, peers discovered on it can jump through it!
                    let source_hop = h
                        .config
                        .url
                        .strip_prefix("ssh://")
                        .and_then(|auth| chain_jump_hosts(h.config.jump_host.as_deref(), Some(auth)));

                    match h.config.backend {
                        HostBackend::Rex => {
                            if let Some(c) = self.client_for(&h.config.id).await {
                                if let Ok(list) = c.call_as::<RemoteHostList>("hosts.list", None).await {
                                    for remote in list.hosts {
                                        if remote.endpoints.is_empty() {
                                            continue;
                                        }
                                        let normalized: Vec<String> = remote
                                            .endpoints
                                            .iter()
                                            .filter_map(|e| crate::config::normalize_host_url(e).ok())
                                            .collect();
                                        let picked = normalized
                                            .iter()
                                            .find(|u| u.starts_with("https://") || u.starts_with("http://"))
                                            .or_else(|| normalized.first())
                                            .cloned();
                                        if let Some(url) = picked {
                                            let jump = if url.starts_with("ssh://") {
                                                source_hop.clone()
                                            } else {
                                                None
                                            };
                                            found.push(DiscoveredRemote {
                                                id: format!("rex-{}-{}", h.config.id, remote.id),
                                                label: remote.label,
                                                url,
                                                backend: HostBackend::Rex,
                                                jump_host: jump,
                                                source_label: format!("{} (rex)", h.config.label),
                                                detail: "rex peer".to_string(),
                                                supports_both_backends: false,
                                            });
                                        }
                                    }
                                }
                            }
                        }
                        HostBackend::HerdrCore => {
                            if let Some(rt) = self.herdr_for(&h.config.id).await {
                                let client = rt.client.lock().await.clone();
                                if let Some(c) = client {
                                    // 1. Discover machines registered on this herdr-core daemon (`machine.list`)
                                    if let Ok(machines) = c.list_machines().await {
                                        for m in machines {
                                            if m.via || m.target.trim().is_empty() {
                                                continue;
                                            }
                                            if let Ok(url) = crate::config::normalize_host_url_for_backend(
                                                &m.target,
                                                HostBackend::HerdrCore,
                                            ) {
                                                let label = if !m.name.trim().is_empty() {
                                                    m.name.clone()
                                                } else if !m.host.trim().is_empty() {
                                                    m.host.clone()
                                                } else {
                                                    crate::config::host_label_from(&url)
                                                };
                                                found.push(DiscoveredRemote {
                                                    id: format!("hc-{}-{}", h.config.id, m.id),
                                                    label,
                                                    url,
                                                    backend: HostBackend::HerdrCore,
                                                    jump_host: source_hop.clone(),
                                                    source_label: format!("{} (herdr-core)", h.config.label),
                                                    detail: format!("machine · {}", m.state),
                                                    supports_both_backends: false,
                                                });
                                            }
                                        }
                                    }
                                    // 2. For remote herdr-core hosts, also inspect remote ~/.ssh/config to discover internal hosts reachable via jump!
                                    if !h.config.url.starts_with("local://") {
                                        let ssh_cfg = match c.read_file(".ssh/config").await {
                                            Ok(t) => Some(t),
                                            Err(_) => c.read_file("~/.ssh/config").await.ok(),
                                        };
                                        if let Some(text) = ssh_cfg {
                                            found.extend(discovered_from_remote_ssh_config(
                                                &text,
                                                &h.config.id,
                                                &h.config.label,
                                                source_hop.as_deref(),
                                                HostBackend::HerdrCore,
                                            ));
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                // When discovering globally, also include local ~/.ssh/config hosts
                if from_host_id.is_none() {
                    found.extend(discover_local_ssh_config());
                }

                // Deduplicate by (backend, url, jump_host) preserving order
                let mut seen: HashSet<(u8, String, Option<String>)> = HashSet::new();
                found.retain(|item| {
                    let bk = if item.backend == HostBackend::HerdrCore { 1 } else { 0 };
                    seen.insert((bk, item.url.to_ascii_lowercase(), item.jump_host.clone()))
                });

                if let Ok(mut dst) = self.discovered.write() {
                    *dst = found;
                }
                if let Ok(mut d) = self.discovering.write() {
                    *d = false;
                }
                self.notify_ui();
            }
            HostCommand::ApplyTerminalTheme { theme } => {
                let snaps = self.snapshots();
                for h in snaps {
                    if h.status != ConnStatus::Online {
                        continue;
                    }
                    match h.config.backend {
                        HostBackend::HerdrCore => {
                            if let Some(rt) = self.herdr_for(&h.config.id).await {
                                let client = rt.client.lock().await.clone();
                                if let Some(c) = client {
                                    let chans: Vec<u32> =
                                        rt.attached_channels.lock().await.values().copied().collect();
                                    for ch in chans {
                                        c.send_facts(ch, theme);
                                    }
                                }
                            }
                        }
                        HostBackend::Rex => {
                            if let Some(c) = self.client_for(&h.config.id).await {
                                let args = json!({
                                    "foreground": theme.fg_hex(),
                                    "background": theme.bg_hex(),
                                    "cursor": theme.cursor_hex(),
                                    "scheme": theme.scheme(),
                                });
                                for (sid, view) in &h.views {
                                    for win in &view.windows {
                                        for blk in win.terminal_blocks() {
                                            let _ = c
                                                .call(
                                                    &format!("{TERMINAL_CREATOR}.set_theme"),
                                                    Some(json!({
                                                        "session_id": sid,
                                                        "block_id": blk.block_id,
                                                        "args": args,
                                                    })),
                                                )
                                                .await;
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            HostCommand::ImportHosts { from_host_id } => {
                let source_hop = self.snapshots().into_iter().find(|h| h.config.id == from_host_id).and_then(|h| {
                    h.config
                        .url
                        .strip_prefix("ssh://")
                        .and_then(|auth| chain_jump_hosts(h.config.jump_host.as_deref(), Some(auth)))
                });
                if let Some(c) = self.client_for(&from_host_id).await {
                    if let Ok(list) = c.call_as::<RemoteHostList>("hosts.list", None).await {
                        for remote in list.hosts {
                            if remote.endpoints.is_empty() {
                                continue;
                            }
                            let normalized: Vec<String> = remote
                                .endpoints
                                .iter()
                                .filter_map(|e| crate::config::normalize_host_url(e).ok())
                                .collect();
                            // Prefer https/http, fall back to ssh:// (just like Chompy!)
                            let picked = normalized
                                .iter()
                                .find(|u| u.starts_with("https://") || u.starts_with("http://"))
                                .or_else(|| normalized.first())
                                .cloned();
                            if let Some(url) = picked {
                                let jump_host = if url.starts_with("ssh://") {
                                    source_hop.clone()
                                } else {
                                    None
                                };
                                let cfg = HostConfig {
                                    id: uuid::Uuid::new_v4().to_string(),
                                    label: remote.label,
                                    url,
                                    backup_url: None,
                                    backend: HostBackend::Rex,
                                    jump_hops: jump_host
                                        .as_deref()
                                        .map(|j| {
                                            j.split(',')
                                                .map(str::trim)
                                                .filter(|s| !s.is_empty())
                                                .map(|s| crate::config::JumpHopConfig {
                                                    host: s.to_string(),
                                                    password: None,
                                                })
                                                .collect()
                                        })
                                        .unwrap_or_default(),
                                    jump_host,
                                    ssh_password: None,
                                    icon: remote.icon,
                                    allow_duplicate: false,
                                };
                                self.send(HostCommand::AddHost { config: cfg });
                            }
                        }
                    }
                }
            }
            HostCommand::RefreshShellProfiles { host_id } => {
                self.spawn_probe_shell_catalog(host_id);
            }
            HostCommand::NewSession { host_id, label, shell } => {
                if let Some(rt) = self.herdr_for(&host_id).await {
                    let client = rt.client.lock().await.clone();
                    if let Some(c) = client {
                        let theme = self.current_theme_spec();
                        let argv = shell.as_ref().map(|s| s.herdr_argv()).unwrap_or_default();
                        let guard = PendingCreateGuard::acquire(&rt.pending_creates);
                        match c.run_shell_with_argv(None, &argv, 100, 32, Some(theme)).await {
                            Ok(mut term) => {
                                if term.state.is_empty() {
                                    term.state = "live".to_string();
                                }
                                let addr = term.address.clone();
                                rt.terminals.lock().await.insert(addr.clone(), term);
                                let new_sid = {
                                    let mut layout = rt.layout.lock().await;
                                    let sid = layout.add_session(label, addr.clone());
                                    layout.set_block_owner(&addr, local_peer_summary());
                                    sid
                                };
                                drop(guard);
                                self.sync_herdr_snapshot_with_targets(
                                    &host_id,
                                    &rt,
                                    true,
                                    HerdrSyncTargets::for_origin(HerdrSessionOrigin::HerdrApp, true),
                                    &HashSet::new(),
                                )
                                .await;
                                self.sync_herdr_where_labels_for_session(&rt, &new_sid, Some(&addr), true)
                                    .await;
                            }
                            Err(err) => {
                                drop(guard);
                                eprintln!("herdr-core NewSession run_shell failed: {err}");
                                self.sync_herdr_snapshot(&host_id, &rt, false).await;
                            }
                        }
                    }
                    return;
                }
                if let Some(c) = self.client_for(&host_id).await {
                    let block_obj = build_rex_shell_block_obj(None, shell.as_ref());
                    let mut p = json!({
                        "initial_windows": [{ "layout": { "block": block_obj } }]
                    });
                    if let Some(lbl) = label.filter(|s| !s.trim().is_empty()) {
                        p["label"] = Value::String(lbl);
                    }
                    let _ = c.call("session.create", Some(p)).await;
                }
            }
            HostCommand::NewWindow { host_id, session_id, anchor_block_id, shell } => {
                let cwd = self
                    .resolve_block_cwd(&host_id, &session_id, anchor_block_id.as_deref())
                    .await;
                let (init_cols, init_rows) = anchor_block_id
                    .as_deref()
                    .and_then(|bid| self.terminal_state(&host_id, bid))
                    .and_then(|st| st.desired_size())
                    .unwrap_or((100, 32));
                if let Some(rt) = self.herdr_for(&host_id).await {
                    let client = rt.client.lock().await.clone();
                    if let Some(c) = client {
                        let theme = self.current_theme_spec();
                        let argv = shell.as_ref().map(|s| s.herdr_argv()).unwrap_or_default();
                        let guard = PendingCreateGuard::acquire(&rt.pending_creates);
                        match c
                            .run_shell_with_argv(cwd.as_deref(), &argv, init_cols, init_rows, Some(theme))
                            .await
                        {
                            Ok(mut term) => {
                                if term.state.is_empty() {
                                    term.state = "live".to_string();
                                }
                                let addr = term.address.clone();
                                rt.terminals.lock().await.insert(addr.clone(), term);
                                let (target_sid, origin) = {
                                    let mut layout = rt.layout.lock().await;
                                    let target_sid = if layout.add_window(&session_id, addr.clone()).is_none() {
                                        layout.add_session(None, addr.clone())
                                    } else {
                                        session_id.clone()
                                    };
                                    layout.set_block_owner(&addr, local_peer_summary());
                                    let origin = layout
                                        .session_origin(&target_sid)
                                        .unwrap_or(HerdrSessionOrigin::HerdrApp);
                                    (target_sid, origin)
                                };
                                drop(guard);
                                self.sync_herdr_snapshot_with_targets(
                                    &host_id,
                                    &rt,
                                    true,
                                    HerdrSyncTargets::for_origin(origin, true),
                                    &HashSet::new(),
                                )
                                .await;
                                if origin == HerdrSessionOrigin::HerdrApp {
                                    self.sync_herdr_where_labels_for_session(
                                        &rt,
                                        &target_sid,
                                        Some(&addr),
                                        true,
                                    )
                                    .await;
                                }
                            }
                            Err(err) => {
                                drop(guard);
                                eprintln!("herdr-core NewWindow run_shell failed: {err}");
                                self.sync_herdr_snapshot(&host_id, &rt, false).await;
                            }
                        }
                    }
                    return;
                }
                if let Some(c) = self.client_for(&host_id).await {
                    let block_obj = build_rex_shell_block_obj(cwd.as_deref(), shell.as_ref());
                    let _ = c
                        .call(
                            "session.new_window",
                            Some(json!({
                                "session_id": session_id,
                                "focus": true,
                                "layout": { "block": block_obj }
                            })),
                        )
                        .await;
                }
            }
            HostCommand::NewWindowAtCwd { host_id, session_id, cwd, shell } => {
                if let Some(rt) = self.herdr_for(&host_id).await {
                    let client = rt.client.lock().await.clone();
                    if let Some(c) = client {
                        let theme = self.current_theme_spec();
                        let argv = shell.as_ref().map(|s| s.herdr_argv()).unwrap_or_default();
                        let guard = PendingCreateGuard::acquire(&rt.pending_creates);
                        let dir = (!cwd.trim().is_empty()).then_some(cwd.as_str());
                        match c.run_shell_with_argv(dir, &argv, 100, 32, Some(theme)).await {
                            Ok(mut term) => {
                                if term.state.is_empty() {
                                    term.state = "live".to_string();
                                }
                                let addr = term.address.clone();
                                rt.terminals.lock().await.insert(addr.clone(), term);
                                let (target_sid, origin) = {
                                    let mut layout = rt.layout.lock().await;
                                    let target_sid = if layout.add_window(&session_id, addr.clone()).is_none() {
                                        layout.add_session(None, addr.clone())
                                    } else {
                                        session_id.clone()
                                    };
                                    layout.set_block_owner(&addr, local_peer_summary());
                                    let origin = layout
                                        .session_origin(&target_sid)
                                        .unwrap_or(HerdrSessionOrigin::HerdrApp);
                                    (target_sid, origin)
                                };
                                drop(guard);
                                self.sync_herdr_snapshot_with_targets(
                                    &host_id,
                                    &rt,
                                    true,
                                    HerdrSyncTargets::for_origin(origin, true),
                                    &HashSet::new(),
                                )
                                .await;
                                if origin == HerdrSessionOrigin::HerdrApp {
                                    self.sync_herdr_where_labels_for_session(
                                        &rt,
                                        &target_sid,
                                        Some(&addr),
                                        true,
                                    )
                                    .await;
                                }
                            }
                            Err(err) => {
                                drop(guard);
                                eprintln!("herdr-core NewWindowAtCwd run_shell failed: {err}");
                                self.sync_herdr_snapshot(&host_id, &rt, false).await;
                            }
                        }
                    }
                    return;
                }
                if let Some(c) = self.client_for(&host_id).await {
                    let block_obj = build_rex_shell_block_obj(Some(cwd.as_str()), shell.as_ref());
                    let _ = c
                        .call(
                            "session.new_window",
                            Some(json!({
                                "session_id": session_id,
                                "focus": true,
                                "layout": { "block": block_obj }
                            })),
                        )
                        .await;
                }
            }
            HostCommand::CreateWorktree {
                request_id,
                host_id,
                session_id,
                repo_root,
                branch,
                target_path,
                open_in_new_tab,
            } => {
                let target = self
                    .snapshots()
                    .into_iter()
                    .find(|h| h.config.id == host_id)
                    .map(|h| HostGitTarget::from_host_url(&h.config, &h.active_transport_url()))
                    .unwrap_or(HostGitTarget::Unsupported);
                match create_worktree(&target, &repo_root, &branch, &target_path).await {
                    Ok(()) => {
                        self.schedule_git_probe(&host_id, &repo_root, true);
                        self.schedule_git_probe(&host_id, &target_path, true);
                        if open_in_new_tab {
                            self.send(HostCommand::NewWindowAtCwd {
                                host_id: host_id.clone(),
                                session_id,
                                cwd: target_path,
                                shell: None,
                            });
                        }
                        self.set_worktree_op(WorktreeOpResult {
                            request_id,
                            ok: true,
                            message: None,
                        });
                    }
                    Err(e) => {
                        self.set_worktree_op(WorktreeOpResult {
                            request_id,
                            ok: false,
                            message: Some(e.to_string()),
                        });
                    }
                }
            }
            HostCommand::RemoveWorktree {
                request_id,
                host_id,
                session_id,
                repo_root,
                worktree_path,
                force,
                close_tabs,
            } => {
                let target = self
                    .snapshots()
                    .into_iter()
                    .find(|h| h.config.id == host_id)
                    .map(|h| HostGitTarget::from_host_url(&h.config, &h.active_transport_url()))
                    .unwrap_or(HostGitTarget::Unsupported);
                match remove_worktree(&target, &repo_root, &worktree_path, force).await {
                    Ok(()) => {
                        if close_tabs {
                            let win_ids = self
                                .snapshots()
                                .into_iter()
                                .find(|h| h.config.id == host_id)
                                .map(|h| h.session_tabs_in_worktree(&session_id, &worktree_path))
                                .unwrap_or_default();
                            for wid in win_ids {
                                self.send(HostCommand::CloseWindow {
                                    host_id: host_id.clone(),
                                    session_id: session_id.clone(),
                                    window_id: wid,
                                });
                            }
                        }
                        // Refresh repo worktrees immediately so removed worktree disappears from sidebar
                        self.schedule_git_probe(&host_id, &repo_root, true);
                        self.set_worktree_op(WorktreeOpResult {
                            request_id,
                            ok: true,
                            message: None,
                        });
                    }
                    Err(e) => {
                        self.set_worktree_op(WorktreeOpResult {
                            request_id,
                            ok: false,
                            message: Some(e.to_string()),
                        });
                    }
                }
            }
            HostCommand::RefreshWorktrees { host_id, cwd } => {
                self.schedule_git_probe(&host_id, &cwd, true);
            }
            HostCommand::NewFloatingPane {
                host_id,
                session_id,
                window_id,
                anchor_block_id,
                shell,
            } => {
                let cwd = self
                    .resolve_block_cwd(&host_id, &session_id, anchor_block_id.as_deref())
                    .await;
                let bounds = self.next_floating_bounds(&host_id, &session_id, window_id.as_deref());
                let (init_cols, init_rows) = anchor_block_id
                    .as_deref()
                    .and_then(|bid| self.terminal_state(&host_id, bid))
                    .and_then(|st| st.desired_size())
                    .map(|(c, r)| (((c as f64 * bounds[2]) as u16).max(40), ((r as f64 * bounds[3]) as u16).max(12)))
                    .unwrap_or((80, 24));
                if let Some(rt) = self.herdr_for(&host_id).await {
                    let client = rt.client.lock().await.clone();
                    if let Some(c) = client {
                        let theme = self.current_theme_spec();
                        let argv = shell.as_ref().map(|s| s.herdr_argv()).unwrap_or_default();
                        let guard = PendingCreateGuard::acquire(&rt.pending_creates);
                        match c
                            .run_shell_with_argv(cwd.as_deref(), &argv, init_cols, init_rows, Some(theme))
                            .await
                        {
                            Ok(mut term) => {
                                if term.state.is_empty() {
                                    term.state = "live".to_string();
                                }
                                let addr = term.address.clone();
                                rt.terminals.lock().await.insert(addr.clone(), term);
                                let (target_sid, origin) = {
                                    let mut layout = rt.layout.lock().await;
                                    let target_sid = if layout
                                        .add_floating_layer(&session_id, window_id.as_deref(), addr.clone(), bounds)
                                        .is_none()
                                    {
                                        layout.add_session(None, addr.clone())
                                    } else {
                                        session_id.clone()
                                    };
                                    layout.set_block_owner(&addr, local_peer_summary());
                                    let origin = layout
                                        .session_origin(&target_sid)
                                        .unwrap_or(HerdrSessionOrigin::RettyFallback);
                                    (target_sid, origin)
                                };
                                drop(guard);
                                let targets = if target_sid != session_id {
                                    HerdrSyncTargets::for_origin(origin, true)
                                } else {
                                    HerdrSyncTargets::retty_only()
                                };
                                self.sync_herdr_snapshot_with_targets(
                                    &host_id,
                                    &rt,
                                    true,
                                    targets,
                                    &HashSet::new(),
                                )
                                .await;
                            }
                            Err(err) => {
                                drop(guard);
                                eprintln!("herdr-core NewFloatingPane run_shell failed: {err}");
                                self.sync_herdr_snapshot(&host_id, &rt, false).await;
                            }
                        }
                    }
                    return;
                }
                if let Some(c) = self.client_for(&host_id).await {
                    let target_wid = window_id.or_else(|| {
                        self.snapshots.read().ok().and_then(|snaps| {
                            snaps
                                .iter()
                                .find(|h| h.config.id == host_id)
                                .and_then(|h| h.views.get(&session_id))
                                .and_then(|v| v.windows.first())
                                .map(|w| w.window_id.clone())
                        })
                    });
                    let block_obj = build_rex_shell_block_obj(cwd.as_deref(), shell.as_ref());
                    if let Some(wid) = target_wid {
                        let _ = c
                            .call(
                                "session.new_layer",
                                Some(json!({
                                    "session_id": session_id,
                                    "window_id": wid,
                                    "bounds": bounds,
                                    "focus": true,
                                    "layout": { "block": block_obj }
                                })),
                            )
                            .await;
                    } else {
                        let _ = c
                            .call(
                                "session.new_window",
                                Some(json!({
                                    "session_id": session_id,
                                    "focus": true,
                                    "layout": { "block": block_obj }
                                })),
                            )
                            .await;
                    }
                }
            }
            HostCommand::FloatBlock {
                host_id,
                session_id,
                window_id,
                block_id,
            } => {
                let bounds = self.next_floating_bounds(&host_id, &session_id, window_id.as_deref());
                if let Some(rt) = self.herdr_for(&host_id).await {
                    let origin = {
                        let mut layout = rt.layout.lock().await;
                        let o = layout
                            .session_origin(&session_id)
                            .unwrap_or(HerdrSessionOrigin::RettyFallback);
                        layout.float_block(&session_id, &block_id, bounds);
                        o
                    };
                    self.sync_herdr_snapshot_with_targets(
                        &host_id,
                        &rt,
                        true,
                        HerdrSyncTargets::for_origin(origin, true),
                        &HashSet::new(),
                    )
                    .await;
                    return;
                }
                if let Some(c) = self.client_for(&host_id).await {
                    let _ = c
                        .call(
                            "session.float_block",
                            Some(json!({
                                "session_id": session_id,
                                "block_id": block_id,
                                "bounds": bounds,
                            })),
                        )
                        .await;
                }
            }
            HostCommand::UnfloatBlock {
                host_id,
                session_id,
                block_id,
                anchor_tiled_block_id,
            } => {
                if let Some(rt) = self.herdr_for(&host_id).await {
                    let origin = {
                        let mut layout = rt.layout.lock().await;
                        let o = layout
                            .session_origin(&session_id)
                            .unwrap_or(HerdrSessionOrigin::RettyFallback);
                        layout.unfloat_block(&session_id, &block_id);
                        o
                    };
                    self.sync_herdr_snapshot_with_targets(
                        &host_id,
                        &rt,
                        true,
                        HerdrSyncTargets::for_origin(origin, true),
                        &HashSet::new(),
                    )
                    .await;
                    return;
                }
                if let Some(c) = self.client_for(&host_id).await {
                    if let Some(anchor) = anchor_tiled_block_id {
                        let _ = c
                            .call(
                                "session.move_block",
                                Some(json!({
                                    "session_id": session_id,
                                    "block_id": block_id,
                                    "anchor_block_id": anchor,
                                    "direction": "horizontal",
                                    "side": "after",
                                })),
                            )
                            .await;
                    } else if let Ok(created) = c
                        .call(
                            "session.new_window",
                            Some(json!({
                                "session_id": session_id,
                                "focus": true,
                                "layout": { "block": { "flavor": SHELL_FLAVOR } }
                            })),
                        )
                        .await
                    {
                        if let Some(placeholder) = created
                            .get("block_ids")
                            .and_then(|v| v.as_array())
                            .and_then(|a| a.first())
                            .and_then(|v| v.as_str())
                        {
                            let _ = c
                                .call(
                                    "session.move_block",
                                    Some(json!({
                                        "session_id": session_id,
                                        "block_id": block_id,
                                        "anchor_block_id": placeholder,
                                        "direction": "horizontal",
                                        "side": "after",
                                    })),
                                )
                                .await;
                            let _ = c
                                .call(
                                    "block.close",
                                    Some(json!({ "session_id": session_id, "block_id": placeholder })),
                                )
                                .await;
                        }
                    }
                }
            }
            HostCommand::RaiseLayer {
                host_id,
                session_id,
                layer_id,
            } => {
                if let Some(rt) = self.herdr_for(&host_id).await {
                    if rt.layout.lock().await.raise_layer(&session_id, &layer_id) {
                        self.sync_herdr_snapshot(&host_id, &rt, true).await;
                    }
                    return;
                }
                if let Some(c) = self.client_for(&host_id).await {
                    let _ = c
                        .call(
                            "session.raise_layer",
                            Some(json!({
                                "session_id": session_id,
                                "layer_id": layer_id,
                            })),
                        )
                        .await;
                }
            }
            HostCommand::ResizeLayer {
                host_id,
                session_id,
                layer_id,
                bounds,
            } => {
                let w = bounds[2].clamp(0.18, 1.0);
                let h = bounds[3].clamp(0.16, 1.0);
                let x = bounds[0].clamp(0.0, (1.0 - w).max(0.0));
                let y = bounds[1].clamp(0.0, (1.0 - h).max(0.0));
                let clamped = [x, y, w, h];
                if let Some(rt) = self.herdr_for(&host_id).await {
                    if rt
                        .layout
                        .lock()
                        .await
                        .resize_layer(&session_id, &layer_id, clamped)
                    {
                        self.sync_herdr_snapshot(&host_id, &rt, true).await;
                    }
                    return;
                }
                if let Some(c) = self.client_for(&host_id).await {
                    let _ = c
                        .call(
                            "session.resize_layer",
                            Some(json!({
                                "session_id": session_id,
                                "layer_id": layer_id,
                                "bounds": clamped,
                            })),
                        )
                        .await;
                }
            }
            HostCommand::SplitBlock { host_id, session_id, anchor_block_id, direction, shell } => {
                let cwd = self
                    .resolve_block_cwd(&host_id, &session_id, Some(&anchor_block_id))
                    .await;
                let (init_cols, init_rows) = self
                    .terminal_state(&host_id, &anchor_block_id)
                    .and_then(|st| st.desired_size())
                    .map(|(c, r)| {
                        if direction == "horizontal" {
                            ((c / 2).max(20), r)
                        } else {
                            (c, (r / 2).max(6))
                        }
                    })
                    .unwrap_or((100, 32));
                if let Some(rt) = self.herdr_for(&host_id).await {
                    let client = rt.client.lock().await.clone();
                    if let Some(c) = client {
                        let theme = self.current_theme_spec();
                        let argv = shell.as_ref().map(|s| s.herdr_argv()).unwrap_or_default();
                        let guard = PendingCreateGuard::acquire(&rt.pending_creates);
                        match c
                            .run_shell_with_argv(cwd.as_deref(), &argv, init_cols, init_rows, Some(theme))
                            .await
                        {
                            Ok(mut term) => {
                                if term.state.is_empty() {
                                    term.state = "live".to_string();
                                }
                                let addr = term.address.clone();
                                rt.terminals.lock().await.insert(addr.clone(), term);
                                let origin = {
                                    let mut layout = rt.layout.lock().await;
                                    layout.split_block(&session_id, &anchor_block_id, addr.clone(), &direction);
                                    layout.set_block_owner(&addr, local_peer_summary());
                                    layout
                                        .session_origin(&session_id)
                                        .unwrap_or(HerdrSessionOrigin::RettyFallback)
                                };
                                drop(guard);
                                self.sync_herdr_snapshot_with_targets(
                                    &host_id,
                                    &rt,
                                    true,
                                    HerdrSyncTargets::for_origin(origin, true),
                                    &HashSet::new(),
                                )
                                .await;
                                if origin == HerdrSessionOrigin::HerdrApp {
                                    self.sync_herdr_where_labels_for_session(
                                        &rt,
                                        &session_id,
                                        Some(&addr),
                                        true,
                                    )
                                    .await;
                                }
                            }
                            Err(err) => {
                                drop(guard);
                                eprintln!("herdr-core SplitBlock run_shell failed: {err}");
                                self.sync_herdr_snapshot(&host_id, &rt, false).await;
                            }
                        }
                    }
                    return;
                }
                if let Some(c) = self.client_for(&host_id).await {
                    let block_obj = build_rex_shell_block_obj(cwd.as_deref(), shell.as_ref());
                    let _ = c
                        .call(
                            "session.new_split",
                            Some(json!({
                                "session_id": session_id,
                                "anchor_id": anchor_block_id,
                                "direction": direction,
                                "side": "after",
                                "layout": { "block": block_obj }
                            })),
                        )
                        .await;
                }
            }
            HostCommand::CloseBlock { host_id, session_id, block_id } => {
                if let Some(rt) = self.herdr_for(&host_id).await {
                    self.drop_terminal(&host_id, &block_id);
                    let (origin, removed_sessions) = {
                        let mut layout = rt.layout.lock().await;
                        let (sid, origin) = layout
                            .session_and_origin_of_block(&block_id)
                            .unwrap_or_else(|| (session_id.clone(), HerdrSessionOrigin::RettyFallback));
                        layout.remove_block(&block_id);
                        let mut removed = HashSet::new();
                        if !layout.sessions.iter().any(|s| s.session_id == sid) {
                            removed.insert(sid);
                        }
                        (origin, removed)
                    };
                    rt.terminals.lock().await.remove(&block_id);
                    // Immediately refresh local UI so closing feels instant, then kill+rm the
                    // terminal BEFORE pushing `sheprd.spaces`/`herdr-app` so peers never see a
                    // still-live orphan terminal when the doc event arrives.
                    self.sync_herdr_snapshot_with_targets(
                        &host_id,
                        &rt,
                        true,
                        HerdrSyncTargets::none(),
                        &HashSet::new(),
                    )
                    .await;
                    let client = rt.client.lock().await.clone();
                    if let Some(c) = client {
                        let _ = c.kill_and_rm(&block_id).await;
                    }
                    let layout_snap = rt.layout.lock().await.clone();
                    self.push_herdr_docs_to_server(
                        &rt,
                        &layout_snap,
                        HerdrSyncTargets::for_origin(origin, true),
                        &removed_sessions,
                    )
                    .await;
                    return;
                }
                if let Some(c) = self.client_for(&host_id).await {
                    let _ = c
                        .call("block.close", Some(json!({ "session_id": session_id, "block_id": block_id })))
                        .await;
                }
            }
            HostCommand::CloseWindow { host_id, session_id, window_id } => {
                if let Some(rt) = self.herdr_for(&host_id).await {
                    let (blocks, origin, removed_sessions) = {
                        let mut layout = rt.layout.lock().await;
                        let origin = layout
                            .session_origin(&session_id)
                            .unwrap_or(HerdrSessionOrigin::RettyFallback);
                        let blocks = layout.remove_window(&session_id, &window_id);
                        let mut removed = HashSet::new();
                        if !layout.sessions.iter().any(|s| s.session_id == session_id) {
                            removed.insert(session_id.clone());
                        }
                        (blocks, origin, removed)
                    };
                    {
                        let mut terms = rt.terminals.lock().await;
                        for bid in &blocks {
                            self.drop_terminal(&host_id, bid);
                            terms.remove(bid);
                        }
                    }
                    self.sync_herdr_snapshot_with_targets(
                        &host_id,
                        &rt,
                        true,
                        HerdrSyncTargets::none(),
                        &HashSet::new(),
                    )
                    .await;
                    let client = rt.client.lock().await.clone();
                    if let Some(c) = client {
                        for bid in blocks {
                            let _ = c.kill_and_rm(&bid).await;
                        }
                    }
                    let layout_snap = rt.layout.lock().await.clone();
                    self.push_herdr_docs_to_server(
                        &rt,
                        &layout_snap,
                        HerdrSyncTargets::for_origin(origin, true),
                        &removed_sessions,
                    )
                    .await;
                    return;
                }
                if let Some(c) = self.client_for(&host_id).await {
                    let _ = c
                        .call("session.close_window", Some(json!({ "session_id": session_id, "window_id": window_id })))
                        .await;
                }
            }
            HostCommand::CloseSession { host_id, session_id } => {
                if let Some(rt) = self.herdr_for(&host_id).await {
                    let (blocks, origin) = {
                        let mut layout = rt.layout.lock().await;
                        let origin = layout
                            .session_origin(&session_id)
                            .unwrap_or(HerdrSessionOrigin::RettyFallback);
                        let blocks = layout.remove_session(&session_id);
                        (blocks, origin)
                    };
                    {
                        let mut terms = rt.terminals.lock().await;
                        for bid in &blocks {
                            self.drop_terminal(&host_id, bid);
                            terms.remove(bid);
                        }
                    }
                    let mut removed_sessions = HashSet::new();
                    removed_sessions.insert(session_id.clone());
                    self.sync_herdr_snapshot_with_targets(
                        &host_id,
                        &rt,
                        true,
                        HerdrSyncTargets::none(),
                        &HashSet::new(),
                    )
                    .await;
                    let client = rt.client.lock().await.clone();
                    if let Some(c) = client {
                        for bid in blocks {
                            let _ = c.kill_and_rm(&bid).await;
                        }
                    }
                    let layout_snap = rt.layout.lock().await.clone();
                    self.push_herdr_docs_to_server(
                        &rt,
                        &layout_snap,
                        HerdrSyncTargets::for_origin(origin, true),
                        &removed_sessions,
                    )
                    .await;
                    return;
                }
                if let Some(c) = self.client_for(&host_id).await {
                    let _ = c
                        .call("session.destroy", Some(json!({ "session_id": session_id })))
                        .await;
                }
            }
            HostCommand::ZoomBlock { host_id, session_id, block_id } => {
                if let Some(rt) = self.herdr_for(&host_id).await {
                    rt.layout.lock().await.toggle_zoom(&session_id, &block_id);
                    self.sync_herdr_snapshot(&host_id, &rt, true).await;
                    return;
                }
                if let Some(c) = self.client_for(&host_id).await {
                    let _ = c
                        .call("session.zoom_block", Some(json!({ "session_id": session_id, "block_id": block_id })))
                        .await;
                }
            }
            HostCommand::FocusWindow { host_id, session_id, window_id } => {
                if let Some(rt) = self.herdr_for(&host_id).await {
                    {
                        let mut layout = rt.layout.lock().await;
                        if let Some(sess) = layout.sessions.iter_mut().find(|s| s.session_id == session_id) {
                            if sess.windows.iter().any(|w| w.window_id == window_id) {
                                sess.active_window_id = Some(window_id);
                            }
                        }
                    }
                    self.sync_herdr_snapshot_with_targets(
                        &host_id,
                        &rt,
                        true,
                        HerdrSyncTargets::none(),
                        &HashSet::new(),
                    )
                    .await;
                    return;
                }
                if let Some(c) = self.client_for(&host_id).await {
                    let _ = c
                        .call(
                            "session.focus_window",
                            Some(json!({ "session_id": session_id, "window_id": window_id })),
                        )
                        .await;
                }
            }
            HostCommand::FocusBlock { host_id, session_id, block_id } => {
                if let Some(rt) = self.herdr_for(&host_id).await {
                    rt.layout.lock().await.focus_block(&session_id, &block_id);
                    self.sync_herdr_snapshot_with_targets(
                        &host_id,
                        &rt,
                        true,
                        HerdrSyncTargets::none(),
                        &HashSet::new(),
                    )
                    .await;
                    return;
                }
                if let Some(c) = self.client_for(&host_id).await {
                    let _ = c
                        .call(
                            "session.focus_block",
                            Some(json!({ "session_id": session_id, "block_id": block_id })),
                        )
                        .await;
                }
            }
            HostCommand::OwnBlock { host_id, session_id, block_id } => {
                if let Some(rt) = self.herdr_for(&host_id).await {
                    rt.layout.lock().await.focus_block(&session_id, &block_id);
                    self.sync_herdr_snapshot_with_targets(
                        &host_id,
                        &rt,
                        false,
                        HerdrSyncTargets::none(),
                        &HashSet::new(),
                    )
                    .await;
                    return;
                }
                if let Some(c) = self.client_for(&host_id).await {
                    c.call_no_wait(
                        "session.own_block",
                        Some(json!({ "session_id": session_id, "block_ids": [block_id], "mode": "take" })),
                    );
                    let theme = self.current_theme_spec();
                    c.call_no_wait(
                        &format!("{TERMINAL_CREATOR}.set_theme"),
                        Some(json!({
                            "session_id": session_id,
                            "block_id": block_id,
                            "args": {
                                "foreground": theme.fg_hex(),
                                "background": theme.bg_hex(),
                                "cursor": theme.cursor_hex(),
                                "scheme": theme.scheme(),
                            }
                        })),
                    );
                }
            }
            HostCommand::TakeOverBlock {
                host_id,
                session_id,
                block_id,
                cols,
                rows,
                cell_w,
                cell_h,
            } => {
                if let Some(state) = self.terminal_state(&host_id, &block_id) {
                    state.set_desired_size(cols, rows);
                    state.set_desired_cell_px(cell_w, cell_h);
                }
                if let Some(rt) = self.herdr_for(&host_id).await {
                    let client = rt.client.lock().await.clone();
                    let ch = rt.attached_channels.lock().await.get(&block_id).copied();
                    if let (Some(c), Some(ch)) = (client, ch) {
                        c.send_resize(ch, cols, rows);
                    }
                    if let Some(state) = self.terminal_state(&host_id, &block_id) {
                        if let Ok(mut rc) = state.remote_cols.lock() {
                            *rc = cols;
                        }
                        if let Ok(mut rr) = state.remote_rows.lock() {
                            *rr = rows;
                        }
                        if let Ok(mut vt) = state.vt.lock() {
                            vt.resize(cols, rows, cell_w, cell_h);
                        }
                        state.rerender();
                    }
                    let owner_changed = rt
                        .layout
                        .lock()
                        .await
                        .set_block_owner(&block_id, local_peer_summary());
                    if owner_changed {
                        let b2 = self.clone();
                        let hid = host_id.clone();
                        let rt2 = rt.clone();
                        tokio::spawn(async move {
                            b2.sync_herdr_snapshot(&hid, &rt2, true).await;
                        });
                    }
                    return;
                }
                if let Some(c) = self.client_for(&host_id).await {
                    c.call_no_wait(
                        "session.own_block",
                        Some(json!({ "session_id": session_id, "block_ids": [block_id], "mode": "take" })),
                    );
                    c.call_no_wait(
                        &format!("{TERMINAL_CREATOR}.resize"),
                        Some(json!({
                            "session_id": session_id,
                            "block_id": block_id,
                            "args": {
                                "columns": cols,
                                "rows": rows,
                                "cell_width_px": cell_w,
                                "cell_height_px": cell_h,
                            }
                        })),
                    );
                    let theme = self.current_theme_spec();
                    c.call_no_wait(
                        &format!("{TERMINAL_CREATOR}.set_theme"),
                        Some(json!({
                            "session_id": session_id,
                            "block_id": block_id,
                            "args": {
                                "foreground": theme.fg_hex(),
                                "background": theme.bg_hex(),
                                "cursor": theme.cursor_hex(),
                                "scheme": theme.scheme(),
                            }
                        })),
                    );
                }
            }
            HostCommand::ResizeBlock { host_id, session_id, block_id, cols, rows, cell_w, cell_h } => {
                if let Some(state) = self.terminal_state(&host_id, &block_id) {
                    state.set_desired_size(cols, rows);
                    state.set_desired_cell_px(cell_w, cell_h);
                }
                if let Some(rt) = self.herdr_for(&host_id).await {
                    let client = rt.client.lock().await.clone();
                    let ch = rt.attached_channels.lock().await.get(&block_id).copied();
                    let mut owner_changed = false;
                    if let (Some(c), Some(ch)) = (client, ch) {
                        c.send_resize(ch, cols, rows);
                        owner_changed = rt
                            .layout
                            .lock()
                            .await
                            .set_block_owner(&block_id, local_peer_summary());
                    }
                    // Resize local libghostty-vt immediately so rendering matches without lag
                    if let Some(state) = self.terminal_state(&host_id, &block_id) {
                        if let Ok(mut rc) = state.remote_cols.lock() {
                            *rc = cols;
                        }
                        if let Ok(mut rr) = state.remote_rows.lock() {
                            *rr = rows;
                        }
                        if let Ok(mut vt) = state.vt.lock() {
                            vt.resize(cols, rows, cell_w, cell_h);
                        }
                        state.rerender();
                    }
                    if owner_changed {
                        let b2 = self.clone();
                        let hid = host_id.clone();
                        let rt2 = rt.clone();
                        tokio::spawn(async move {
                            b2.sync_herdr_snapshot(&hid, &rt2, true).await;
                        });
                    }
                    return;
                }
                if let Some(c) = self.client_for(&host_id).await {
                    c.call_no_wait(
                        &format!("{TERMINAL_CREATOR}.resize"),
                        Some(json!({
                            "session_id": session_id,
                            "block_id": block_id,
                            "args": {
                                "columns": cols,
                                "rows": rows,
                                "cell_width_px": cell_w,
                                "cell_height_px": cell_h,
                            }
                        })),
                    );
                }
            }
            HostCommand::RenameSession { host_id, session_id, label } => {
                if let Some(rt) = self.herdr_for(&host_id).await {
                    let renamed = {
                        let mut layout = rt.layout.lock().await;
                        if layout.rename_session(&session_id, &label) {
                            Some(
                                layout
                                    .session_origin(&session_id)
                                    .unwrap_or(HerdrSessionOrigin::RettyFallback),
                            )
                        } else {
                            None
                        }
                    };
                    if let Some(origin) = renamed {
                        self.sync_herdr_snapshot_with_targets(
                            &host_id,
                            &rt,
                            true,
                            HerdrSyncTargets::for_origin(origin, false),
                            &HashSet::new(),
                        )
                        .await;
                        if origin == HerdrSessionOrigin::HerdrApp {
                            self.sync_herdr_where_labels_for_session(&rt, &session_id, None, false)
                                .await;
                        }
                    }
                    return;
                }
                if let Some(c) = self.client_for(&host_id).await {
                    let _ = c
                        .call(
                            "session.set_label",
                            Some(json!({ "session_id": session_id, "label": label.trim() })),
                        )
                        .await;
                }
            }
            HostCommand::RenameWindow { host_id, session_id, window_id, label } => {
                if let Some(rt) = self.herdr_for(&host_id).await {
                    let renamed = {
                        let mut layout = rt.layout.lock().await;
                        if layout.rename_window(&session_id, &window_id, &label) {
                            Some(
                                layout
                                    .session_origin(&session_id)
                                    .unwrap_or(HerdrSessionOrigin::RettyFallback),
                            )
                        } else {
                            None
                        }
                    };
                    if let Some(origin) = renamed {
                        self.sync_herdr_snapshot_with_targets(
                            &host_id,
                            &rt,
                            true,
                            HerdrSyncTargets::for_origin(origin, false),
                            &HashSet::new(),
                        )
                        .await;
                        if origin == HerdrSessionOrigin::HerdrApp {
                            self.sync_herdr_where_labels_for_session(&rt, &session_id, None, false)
                                .await;
                        }
                    }
                    return;
                }
                if let Some(c) = self.client_for(&host_id).await {
                    let _ = c
                        .call(
                            "session.set_window_label",
                            Some(json!({
                                "session_id": session_id,
                                "window_id": window_id,
                                "label": label.trim(),
                            })),
                        )
                        .await;
                }
            }
            HostCommand::RenameBlock { host_id, session_id, block_id, label } => {
                if let Some(rt) = self.herdr_for(&host_id).await {
                    if rt.layout.lock().await.rename_block(&block_id, &label) {
                        self.sync_herdr_snapshot(&host_id, &rt, true).await;
                    }
                    return;
                }
                if let Some(c) = self.client_for(&host_id).await {
                    let _ = c
                        .call(
                            "session.set_block_label",
                            Some(json!({
                                "session_id": session_id,
                                "block_id": block_id,
                                "label": label.trim(),
                            })),
                        )
                        .await;
                }
            }
            HostCommand::WriteBlock { host_id, session_id, block_id, text } => {
                if let Some(rt) = self.herdr_for(&host_id).await {
                    let client = rt.client.lock().await.clone();
                    let ch = rt.attached_channels.lock().await.get(&block_id).copied();
                    if let (Some(c), Some(ch)) = (client, ch) {
                        c.send_data(ch, text.as_bytes());
                    }
                    return;
                }
                if let Some(c) = self.client_for(&host_id).await {
                    c.call_no_wait(
                        &format!("{TERMINAL_CREATOR}.write"),
                        Some(json!({
                            "session_id": session_id,
                            "block_id": block_id,
                            "args": { "data": text }
                        })),
                    );
                }
            }
            HostCommand::PasteBlock { host_id, session_id, block_id, text } => {
                if let Some(rt) = self.herdr_for(&host_id).await {
                    let client = rt.client.lock().await.clone();
                    let ch = rt.attached_channels.lock().await.get(&block_id).copied();
                    if let (Some(c), Some(ch)) = (client, ch) {
                        let bracketed = self
                            .terminal_state(&host_id, &block_id)
                            .map(|st| st.bracketed_paste())
                            .unwrap_or(false);
                        let encoded = encode_bracketed_paste(&text, bracketed);
                        c.send_data(ch, &encoded);
                    }
                    return;
                }
                if let Some(c) = self.client_for(&host_id).await {
                    c.call_no_wait(
                        "block.event",
                        Some(json!({
                            "session_id": session_id,
                            "block_id": block_id,
                            "event": { "type": "paste", "payload": { "text": text } }
                        })),
                    );
                }
            }
            HostCommand::ClearBlock { host_id, session_id, block_id } => {
                if let Some(rt) = self.herdr_for(&host_id).await {
                    let is_alt = self
                        .terminal_state(&host_id, &block_id)
                        .map(|st| st.is_alt_screen())
                        .unwrap_or(false);
                    if !is_alt {
                        if let Some(st) = self.terminal_state(&host_id, &block_id) {
                            st.clear_local(true);
                        }
                        let client = rt.client.lock().await.clone();
                        let ch = rt.attached_channels.lock().await.get(&block_id).copied();
                        if let (Some(c), Some(ch)) = (client, ch) {
                            // Ask shell to redraw prompt cleanly at the top row (Ctrl+L)
                            c.send_data(ch, b"\x0c");
                        }
                    }
                    return;
                }
                if let Some(st) = self.terminal_state(&host_id, &block_id) {
                    st.clear_local(false);
                }
                if let Some(c) = self.client_for(&host_id).await {
                    c.call_no_wait(
                        &format!("{TERMINAL_CREATOR}.clear"),
                        Some(json!({
                            "session_id": session_id,
                            "block_id": block_id,
                            "args": {}
                        })),
                    );
                }
            }
            HostCommand::AttachFiles { host_id, session_id, block_id, items } => {
                if items.is_empty() {
                    return;
                }
                let _ = self.handle_attach_files(host_id, session_id, block_id, items).await;
            }
            HostCommand::WheelBlock { host_id, session_id, block_id, x, y, delta_y } => {
                if let Some(rt) = self.herdr_for(&host_id).await {
                    // For alt-screen apps on herdr-core (less, vim, htop), send arrow up/down sequences
                    let client = rt.client.lock().await.clone();
                    let ch = rt.attached_channels.lock().await.get(&block_id).copied();
                    if let (Some(c), Some(ch)) = (client, ch) {
                        let seq: &[u8] = if delta_y < 0 { b"\x1b[A" } else { b"\x1b[B" };
                        for _ in 0..delta_y.unsigned_abs().min(5) {
                            c.send_data(ch, seq);
                        }
                    }
                    return;
                }
                if let Some(c) = self.client_for(&host_id).await {
                    c.call_no_wait(
                        "block.event",
                        Some(json!({
                            "session_id": session_id,
                            "block_id": block_id,
                            "event": {
                                "type": "wheel",
                                "payload": {
                                    "x": x,
                                    "y": y,
                                    "delta_y": delta_y,
                                    "delta_mode": "line",
                                }
                            }
                        })),
                    );
                }
            }
            HostCommand::MoveBlock { host_id, session_id, block_id, anchor_block_id, direction, side } => {
                if let Some(rt) = self.herdr_for(&host_id).await {
                    let origin = {
                        let mut layout = rt.layout.lock().await;
                        layout.move_block(
                            &session_id,
                            &block_id,
                            &anchor_block_id,
                            &direction,
                            &side,
                        );
                        layout
                            .session_origin(&session_id)
                            .unwrap_or(HerdrSessionOrigin::RettyFallback)
                    };
                    self.sync_herdr_snapshot_with_targets(
                        &host_id,
                        &rt,
                        true,
                        HerdrSyncTargets::for_origin(origin, false),
                        &HashSet::new(),
                    )
                    .await;
                    return;
                }
                if let Some(c) = self.client_for(&host_id).await {
                    let _ = c
                        .call(
                            "session.move_block",
                            Some(json!({
                                "session_id": session_id,
                                "block_id": block_id,
                                "anchor_block_id": anchor_block_id,
                                "direction": direction,
                                "side": side,
                            })),
                        )
                        .await;
                }
            }
            HostCommand::SwapBlocks { host_id, session_id, block_id, other_block_id } => {
                if let Some(rt) = self.herdr_for(&host_id).await {
                    let origin = {
                        let mut layout = rt.layout.lock().await;
                        layout.swap_blocks(&session_id, &block_id, &other_block_id);
                        layout
                            .session_origin(&session_id)
                            .unwrap_or(HerdrSessionOrigin::RettyFallback)
                    };
                    self.sync_herdr_snapshot_with_targets(
                        &host_id,
                        &rt,
                        true,
                        HerdrSyncTargets::for_origin(origin, false),
                        &HashSet::new(),
                    )
                    .await;
                    return;
                }
                if let Some(c) = self.client_for(&host_id).await {
                    let _ = c
                        .call(
                            "session.swap_blocks",
                            Some(json!({
                                "session_id": session_id,
                                "block_id": block_id,
                                "other_block_id": other_block_id,
                            })),
                        )
                        .await;
                }
            }
            HostCommand::ResizePane {
                host_id,
                session_id,
                direction,
                before_block_id,
                after_block_id,
                ratio,
            } => {
                let clamped = ratio.clamp(0.1, 0.9);
                if let Some(rt) = self.herdr_for(&host_id).await {
                    let resized_origin = {
                        let mut layout = rt.layout.lock().await;
                        if layout.resize_pane(
                            &session_id,
                            &direction,
                            &before_block_id,
                            &after_block_id,
                            clamped,
                        ) {
                            Some(
                                layout
                                    .session_origin(&session_id)
                                    .unwrap_or(HerdrSessionOrigin::RettyFallback),
                            )
                        } else {
                            None
                        }
                    };
                    if let Some(origin) = resized_origin {
                        self.sync_herdr_snapshot_with_targets(
                            &host_id,
                            &rt,
                            true,
                            HerdrSyncTargets::for_origin(origin, false),
                            &HashSet::new(),
                        )
                        .await;
                    }
                    return;
                }
                if let Some(c) = self.client_for(&host_id).await {
                    let _ = c
                        .call(
                            "session.resize_pane",
                            Some(json!({
                                "session_id": session_id,
                                "direction": direction,
                                "before_block_id": before_block_id,
                                "after_block_id": after_block_id,
                                "ratio": clamped,
                            })),
                        )
                        .await;
                }
            }
            HostCommand::BreakPaneToNewWindow { host_id, session_id, block_id } => {
                if let Some(rt) = self.herdr_for(&host_id).await {
                    let origin = {
                        let mut layout = rt.layout.lock().await;
                        layout.break_pane_to_new_window(&session_id, &block_id);
                        layout
                            .session_origin(&session_id)
                            .unwrap_or(HerdrSessionOrigin::RettyFallback)
                    };
                    self.sync_herdr_snapshot_with_targets(
                        &host_id,
                        &rt,
                        true,
                        HerdrSyncTargets::for_origin(origin, false),
                        &HashSet::new(),
                    )
                    .await;
                    if origin == HerdrSessionOrigin::HerdrApp {
                        self.sync_herdr_where_labels_for_session(
                            &rt,
                            &session_id,
                            Some(&block_id),
                            false,
                        )
                        .await;
                    }
                    return;
                }
                if let Some(c) = self.client_for(&host_id).await {
                    if let Ok(created) = c
                        .call(
                            "session.new_window",
                            Some(json!({
                                "session_id": session_id,
                                "focus": true,
                                "layout": { "block": { "flavor": SHELL_FLAVOR } }
                            })),
                        )
                        .await
                    {
                        if let Some(placeholder) = created
                            .get("block_ids")
                            .and_then(|v| v.as_array())
                            .and_then(|a| a.first())
                            .and_then(|v| v.as_str())
                        {
                            let moved = c
                                .call(
                                    "session.move_block",
                                    Some(json!({
                                        "session_id": session_id,
                                        "block_id": block_id,
                                        "anchor_block_id": placeholder,
                                        "direction": "horizontal",
                                        "side": "after",
                                    })),
                                )
                                .await;
                            let _ = c
                                .call("block.close", Some(json!({ "session_id": session_id, "block_id": placeholder })))
                                .await;
                            let _ = moved;
                        }
                    }
                }
            }
            HostCommand::MoveWindow { host_id, session_id, window_id, before_window_id } => {
                if let Some(rt) = self.herdr_for(&host_id).await {
                    let origin = {
                        let mut layout = rt.layout.lock().await;
                        layout.move_window(
                            &session_id,
                            &window_id,
                            before_window_id.as_deref(),
                        );
                        layout
                            .session_origin(&session_id)
                            .unwrap_or(HerdrSessionOrigin::RettyFallback)
                    };
                    self.sync_herdr_snapshot_with_targets(
                        &host_id,
                        &rt,
                        true,
                        HerdrSyncTargets::for_origin(origin, false),
                        &HashSet::new(),
                    )
                    .await;
                    return;
                }
                if let Some(c) = self.client_for(&host_id).await {
                    let mut p = json!({ "session_id": session_id, "window_id": window_id });
                    if let Some(before) = before_window_id {
                        p["before_window_id"] = Value::String(before);
                    }
                    let _ = c.call("session.move_window", Some(p)).await;
                }
            }
            HostCommand::MoveSession { host_id, session_id, before_session_id } => {
                if let Some(rt) = self.herdr_for(&host_id).await {
                    let origin = {
                        let mut layout = rt.layout.lock().await;
                        layout.move_session(&session_id, before_session_id.as_deref());
                        layout
                            .session_origin(&session_id)
                            .unwrap_or(HerdrSessionOrigin::RettyFallback)
                    };
                    self.sync_herdr_snapshot_with_targets(
                        &host_id,
                        &rt,
                        true,
                        HerdrSyncTargets::for_origin(origin, false),
                        &HashSet::new(),
                    )
                    .await;
                    return;
                }
                if let Some(c) = self.client_for(&host_id).await {
                    let mut p = json!({ "session_id": session_id });
                    if let Some(before) = before_session_id {
                        p["before_session_id"] = Value::String(before);
                    }
                    let _ = c.call("session.move", Some(p)).await;
                }
            }
        }
    }

    async fn handle_attach_files(
        self: &Arc<Self>,
        host_id: String,
        session_id: String,
        block_id: String,
        items: Vec<FileAttachment>,
    ) -> Result<(), String> {
        let Some(host_snap) = self.snapshots().into_iter().find(|h| h.config.id == host_id) else {
            return Err("Host not found".into());
        };
        let term_state = self.terminal_state(&host_id, &block_id);
        let is_local = host_snap.active_url.starts_with("local://")
            || host_snap.active_url.starts_with("unix://");

        let set_status = |msg: Option<String>| {
            if let Some(ref st) = term_state {
                st.set_upload_status(msg);
            }
        };
        let show_temp_error = |msg: String| {
            if let Some(st) = term_state.clone() {
                st.set_upload_status(Some(msg.clone()));
                tokio::spawn(async move {
                    sleep(Duration::from_secs(4)).await;
                    if st.upload_status().as_deref() == Some(msg.as_str()) {
                        st.set_upload_status(None);
                    }
                });
            }
        };

        // 1. Local hosts (local:// or unix://): existing local paths can be pasted directly,
        //    and in-memory clipboard images are persisted locally (or via herdr-core terminal.put).
        if is_local {
            let mut local_paths: Vec<String> = Vec::with_capacity(items.len());
            let herdr_client = if host_snap.config.backend == HostBackend::HerdrCore {
                if let Some(rt) = self.herdr_for(&host_id).await {
                    rt.client.lock().await.clone()
                } else {
                    None
                }
            } else {
                None
            };

            for item in items {
                match item {
                    FileAttachment::LocalPath(path) => {
                        let s = path.to_string_lossy().into_owned();
                        if !s.is_empty() {
                            local_paths.push(s);
                        }
                    }
                    FileAttachment::Bytes { name, bytes } => {
                        if bytes.is_empty() {
                            continue;
                        }
                        let mut saved = None;
                        if let Some(ref c) = herdr_client {
                            if bytes.len() <= 8 * 1024 * 1024 {
                                if let Ok(p) = c.put_terminal(&block_id, &name, &bytes).await {
                                    saved = Some(p);
                                }
                            }
                        }
                        if saved.is_none() {
                            match save_local_upload(&name, &bytes) {
                                Ok(p) => saved = Some(p.to_string_lossy().into_owned()),
                                Err(e) => {
                                    let msg = format!("Paste failed: {e}");
                                    show_temp_error(msg.clone());
                                    return Err(msg);
                                }
                            }
                        }
                        if let Some(p) = saved {
                            local_paths.push(p);
                        }
                    }
                }
            }

            if !local_paths.is_empty() {
                let text = format_paths_for_terminal(&local_paths, cfg!(windows));
                self.send(HostCommand::PasteBlock {
                    host_id,
                    session_id,
                    block_id,
                    text,
                });
                sleep(Duration::from_millis(80)).await;
            }
            return Ok(());
        }

        // 2. Remote hosts (ssh://, http://, https://): read local files into memory and upload!
        const MAX_REMOTE_FILE_BYTES: u64 = 64 * 1024 * 1024;
        const MAX_HERDR_PUT_BYTES: usize = 8 * 1024 * 1024;
        let mut upload_files: Vec<UploadFile> = Vec::with_capacity(items.len());
        for item in items {
            match item {
                FileAttachment::Bytes { name, bytes } => {
                    if !bytes.is_empty() {
                        upload_files.push(UploadFile { name, bytes });
                    }
                }
                FileAttachment::LocalPath(path) => {
                    let path_for_read = path.clone();
                    let read_res = tokio::task::spawn_blocking(move || -> std::result::Result<Vec<u8>, String> {
                        let meta = std::fs::metadata(&path_for_read)
                            .map_err(|e| format!("Read failed: {e}"))?;
                        if meta.is_dir() {
                            return Err("Remote upload supports files only".into());
                        }
                        if meta.len() > MAX_REMOTE_FILE_BYTES {
                            return Err("File too large to upload (>64 MB)".into());
                        }
                        std::fs::read(&path_for_read).map_err(|e| format!("Read failed: {e}"))
                    })
                    .await;
                    let bytes = match read_res {
                        Ok(Ok(b)) => b,
                        Ok(Err(msg)) => {
                            show_temp_error(msg.clone());
                            return Err(msg);
                        }
                        Err(e) => {
                            let msg = format!("Read failed: {e}");
                            show_temp_error(msg.clone());
                            return Err(msg);
                        }
                    };
                    let name = path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .map(String::from)
                        .unwrap_or_else(|| "file".to_string());
                    upload_files.push(UploadFile { name, bytes });
                }
            }
        }
        if upload_files.is_empty() {
            return Ok(());
        }

        let total = upload_files.len();
        set_status(Some(if total == 1 {
            format!("Uploading {}…", upload_files[0].name)
        } else {
            format!("Uploading {total} files…")
        }));

        match host_snap.config.backend {
            HostBackend::Rex => {
                let st_prog = term_state.clone();
                let res = upload_to_rex_terminal(
                    &host_snap.active_url,
                    &session_id,
                    &block_id,
                    &upload_files,
                    move |done, count| {
                        if let Some(ref st) = st_prog {
                            if done < count {
                                st.set_upload_status(Some(format!("Uploading {done}/{count}…")));
                            }
                        }
                    },
                )
                .await;

                match res {
                    Ok(()) => {
                        // Rex automatically pastes the uploaded path(s) into the terminal block.
                        set_status(None);
                        Ok(())
                    }
                    Err(rex_err) => {
                        // Fallback for older ssh:// Rex servers without API rev 11 upload_begin.
                        if let Some(ssh_auth) = host_snap.active_url.strip_prefix("ssh://") {
                            match upload_via_ssh_fallback(ssh_auth, &upload_files).await {
                                Ok(paths) => {
                                    set_status(None);
                                    let win = paths.first().is_some_and(|p| looks_like_windows_path(p));
                                    let text = format_paths_for_terminal(&paths, win);
                                    self.send(HostCommand::PasteBlock {
                                        host_id,
                                        session_id,
                                        block_id,
                                        text,
                                    });
                                    sleep(Duration::from_millis(80)).await;
                                    Ok(())
                                }
                                Err(ssh_err) => {
                                    let msg = format!("Upload failed: {rex_err} / {ssh_err}");
                                    show_temp_error(msg.clone());
                                    Err(msg)
                                }
                            }
                        } else {
                            let msg = format!("Upload failed: {rex_err}");
                            show_temp_error(msg.clone());
                            Err(msg)
                        }
                    }
                }
            }
            HostBackend::HerdrCore => {
                let client = if let Some(rt) = self.herdr_for(&host_id).await {
                    rt.client.lock().await.clone()
                } else {
                    None
                };
                let Some(c) = client else {
                    let msg = "Upload failed: host offline".to_string();
                    show_temp_error(msg.clone());
                    return Err(msg);
                };
                let mut remote_paths = Vec::with_capacity(upload_files.len());
                for (idx, file) in upload_files.iter().enumerate() {
                    if file.bytes.len() > MAX_HERDR_PUT_BYTES {
                        let msg = format!("{} exceeds 8 MB herdr-core limit", file.name);
                        show_temp_error(msg.clone());
                        return Err(msg);
                    }
                    match c.put_terminal(&block_id, &file.name, &file.bytes).await {
                        Ok(p) => {
                            remote_paths.push(p);
                            if idx + 1 < total {
                                set_status(Some(format!("Uploading {}/{total}…", idx + 1)));
                            }
                        }
                        Err(e) => {
                            let msg = format!("Upload failed: {e}");
                            show_temp_error(msg.clone());
                            return Err(msg);
                        }
                    }
                }
                set_status(None);
                if !remote_paths.is_empty() {
                    let win = remote_paths.first().is_some_and(|p| looks_like_windows_path(p));
                    let text = format_paths_for_terminal(&remote_paths, win);
                    self.send(HostCommand::PasteBlock {
                        host_id,
                        session_id,
                        block_id,
                        text,
                    });
                    sleep(Duration::from_millis(80)).await;
                }
                Ok(())
            }
        }
    }

    fn next_floating_bounds(
        &self,
        host_id: &str,
        session_id: &str,
        window_id: Option<&str>,
    ) -> [f64; 4] {
        let existing = self
            .snapshots
            .read()
            .ok()
            .and_then(|snaps| {
                snaps.iter().find(|h| h.config.id == host_id).and_then(|h| {
                    h.views.get(session_id).map(|view| {
                        let win = window_id
                            .and_then(|wid| view.windows.iter().find(|w| w.window_id == wid))
                            .or_else(|| view.windows.first());
                        win.map(|w| w.floating_layers().len()).unwrap_or(0)
                    })
                })
            })
            .unwrap_or(0);
        let step = (existing % 6) as f64 * 0.03;
        let w = 0.68_f64;
        let h = 0.72_f64;
        let x = (0.14 + step).min(1.0 - w - 0.02);
        let y = (0.10 + step).min(1.0 - h - 0.02);
        [x, y, w, h]
    }

    fn persist_hosts(&self) {
        self.persist_hosts_with_dismissed(None);
    }

    fn persist_hosts_with_dismissed(&self, dismissed_local_hc: Option<bool>) {
        let mut cfg = AppConfig::load();
        cfg.hosts = self.snapshots().into_iter().map(|h| h.config).collect();
        if let Some(v) = dismissed_local_hc {
            cfg.dismissed_local_herdr_core = v;
        }
        let _ = cfg.save();
    }
}

fn build_rex_shell_block_obj(cwd: Option<&str>, shell: Option<&ShellProfile>) -> Value {
    let mut block_obj = json!({ "flavor": SHELL_FLAVOR });
    let mut opts = serde_json::Map::new();
    if let Some(dir) = cwd.filter(|s| !s.trim().is_empty()) {
        opts.insert("cwd".to_string(), Value::String(dir.to_string()));
    }
    if let Some(sh) = shell {
        sh.apply_to_rex_options(&mut opts);
    }
    if !opts.is_empty() {
        block_obj["options"] = Value::Object(opts);
    }
    block_obj
}

fn save_local_upload(name: &str, bytes: &[u8]) -> std::io::Result<std::path::PathBuf> {
    let dir = local_uploads_dir();
    std::fs::create_dir_all(&dir)?;
    let safe = sanitize_upload_filename(name);
    let unique = format!(
        "{}-{}",
        &uuid::Uuid::new_v4().simple().to_string()[..8],
        safe
    );
    let path = dir.join(unique);
    std::fs::write(&path, bytes)?;
    Ok(path)
}

fn local_uploads_dir() -> std::path::PathBuf {
    #[cfg(unix)]
    {
        // Prefer ~/.cache/retty/uploads (short, inside $HOME, and zero spaces on macOS/Linux).
        if let Some(home) = dirs::home_dir() {
            return home.join(".cache").join("retty").join("uploads");
        }
    }
    dirs::cache_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("retty")
        .join("uploads")
}

/// Normalize a terminal working directory string (handling `file://host/path` OSC 7 URIs and `%XX` escapes).
pub fn normalize_pwd_path(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let path = if let Some(rest) = trimmed.strip_prefix("file://") {
        let after_host = rest.split_once('/').map(|(_, p)| p).unwrap_or("");
        let decoded = percent_decode_str(after_host);
        // Handle Windows file:///C:/Users/... URIs
        if decoded.len() >= 2 && decoded.as_bytes()[0].is_ascii_alphabetic() && decoded.as_bytes()[1] == b':' {
            decoded
        } else {
            format!("/{decoded}")
        }
    } else {
        trimmed.to_string()
    };
    if path.is_empty() { None } else { Some(path) }
}

fn percent_decode_str(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = |b: u8| match b {
                b'0'..=b'9' => Some(b - b'0'),
                b'a'..=b'f' => Some(b - b'a' + 10),
                b'A'..=b'F' => Some(b - b'A' + 10),
                _ => None,
            };
            if let (Some(hi), Some(lo)) = (hex(bytes[i + 1]), hex(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub fn looks_like_windows_path(path: &str) -> bool {
    let b = path.as_bytes();
    (b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/'))
        || path.starts_with(r"\\")
}

/// Escape a single file path for pasting into a shell or coding agent prompt.
pub fn escape_path_for_shell(path: &str, windows_shell: bool) -> String {
    if windows_shell {
        if path.chars().any(|c| c.is_whitespace() || matches!(c, '&' | '|' | '<' | '>' | '^' | '(' | ')' | ';' | '\'')) {
            format!("\"{}\"", path.replace('"', "\\\""))
        } else {
            path.to_string()
        }
    } else {
        let mut out = String::with_capacity(path.len() + 4);
        for ch in path.chars() {
            if matches!(
                ch,
                ' ' | '\t'
                    | '\\'
                    | '"'
                    | '\''
                    | '('
                    | ')'
                    | '['
                    | ']'
                    | '{'
                    | '}'
                    | '&'
                    | '|'
                    | ';'
                    | '<'
                    | '>'
                    | '$'
                    | '`'
                    | '!'
                    | '*'
                    | '?'
                    | '#'
                    | '~'
            ) {
                out.push('\\');
            }
            out.push(ch);
        }
        out
    }
}

pub fn format_paths_for_terminal(paths: &[String], windows_shell: bool) -> String {
    paths
        .iter()
        .map(|p| escape_path_for_shell(p, windows_shell))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Encode pasted text for raw PTY delivery, honoring DEC mode 2004 bracketed paste and stripping
/// any embedded `\x1b[201~` terminator to prevent bracketed-paste breakout.
pub fn encode_bracketed_paste(text: &str, bracketed: bool) -> Vec<u8> {
    if !bracketed {
        return text.as_bytes().to_vec();
    }
    let clean = text.replace("\x1b[201~", "");
    let mut out = Vec::with_capacity(clean.len() + 12);
    out.extend_from_slice(b"\x1b[200~");
    out.extend_from_slice(clean.as_bytes());
    out.extend_from_slice(b"\x1b[201~");
    out
}

/// Helper: pick the representative block for a window (most urgent agent, else focused, else first).
pub fn representative_block(win: &WindowView, blocks: &HashMap<String, BlockMeta>) -> Option<String> {
    let ids: Vec<&str> = win.terminal_blocks().into_iter().map(|b| b.block_id.as_str()).collect();
    let urgent = ids
        .iter()
        .max_by_key(|&&id| blocks.get(id).and_then(|m| m.top_status()).map(|s| status_rank(&s.state)).unwrap_or(0))
        .copied();
    let urgent_rank = urgent
        .and_then(|id| blocks.get(id))
        .and_then(|m| m.top_status())
        .map(|s| status_rank(&s.state))
        .unwrap_or(0);
    if urgent_rank >= 3 {
        return urgent.map(String::from);
    }
    win.focused_block_id
        .as_deref()
        .filter(|id| ids.contains(id))
        .or_else(|| ids.first().copied())
        .map(String::from)
}

pub fn pretty_path(pwd: Option<&str>) -> Option<String> {
    let mut path = normalize_pwd_path(pwd?)?;
    if let Some(rest) = path.strip_prefix("/Users/") {
        if let Some((_, sub)) = rest.split_once('/') {
            path = format!("~/{sub}");
        } else {
            path = "~".to_string();
        }
    } else if let Some(rest) = path.strip_prefix("/home/") {
        if let Some((_, sub)) = rest.split_once('/') {
            path = format!("~/{sub}");
        } else {
            path = "~".to_string();
        }
    }
    Some(path)
}

fn strip_program_ext(raw_name: &str) -> String {
    let base = raw_name
        .trim()
        .trim_matches(|c| c == '"' || c == '\'')
        .trim_start_matches('-')
        .to_ascii_lowercase();
    let stripped = base
        .strip_suffix(".exe")
        .or_else(|| base.strip_suffix(".cmd"))
        .or_else(|| base.strip_suffix(".bat"))
        .or_else(|| base.strip_suffix(".com"))
        .or_else(|| base.strip_suffix(".py"))
        .or_else(|| base.strip_suffix(".js"))
        .or_else(|| base.strip_suffix(".mjs"))
        .or_else(|| base.strip_suffix(".cjs"))
        .or_else(|| base.strip_suffix(".ts"))
        .or_else(|| base.strip_suffix(".rb"))
        .or_else(|| base.strip_suffix(".sh"))
        .or_else(|| base.strip_suffix(".jar"))
        .unwrap_or(&base);
    stripped.to_string()
}

fn clean_program_token(raw: &str) -> String {
    let trimmed = raw.trim();
    // Unwrap leading quoted executable path (e.g. `"C:\Program Files\PowerShell\7\pwsh.exe" -NoLogo`).
    let candidate = if let Some(quote) = trimmed.chars().next().filter(|&c| c == '"' || c == '\'') {
        let rest = &trimmed[quote.len_utf8()..];
        rest.split(quote).next().unwrap_or(rest).trim()
    } else if looks_like_path(trimmed) {
        // Preserve spaces in paths like `C:\Program Files\PowerShell\7\pwsh.exe`, while trimming
        // trailing CLI flags after an executable suffix (e.g. `pwsh.exe -NoLogo`).
        let lc = trimmed.to_ascii_lowercase();
        let mut end = trimmed.len();
        for ext in [".exe", ".cmd", ".bat", ".com"] {
            if let Some(pos) = lc.find(ext) {
                let after = pos + ext.len();
                if after == trimmed.len()
                    || trimmed[after..].starts_with(char::is_whitespace)
                {
                    end = after;
                    break;
                }
            }
        }
        &trimmed[..end]
    } else {
        trimmed.split_whitespace().next().unwrap_or("")
    };
    let file = candidate.rsplit(['/', '\\']).next().unwrap_or("");
    strip_program_ext(file)
}

/// Detect version-stamped binary names such as `19.4.7` (omp), `2.1.70` (claude), or `v22.14.0`
/// so parent directory inspection can recover the real tool name (`.../omp/versions/19.4.7` -> `"omp"`).
fn is_version_token(name: &str) -> bool {
    let trimmed = name.trim().trim_start_matches('v');
    if !trimmed.contains('.') {
        return false;
    }
    let mut parts = trimmed.split('.');
    let Some(first) = parts.next() else {
        return false;
    };
    let Some(second) = parts.next() else {
        return false;
    };
    !first.is_empty()
        && first.bytes().all(|b| b.is_ascii_digit())
        && !second.is_empty()
        && second.bytes().take_while(|b| b.is_ascii_digit()).count() > 0
        && trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'+' | b'_'))
}

/// Extract the meaningful program name from Rex's `script` / `invoked_path` path (e.g.
/// `/Users/.../.hermes/hermes-agent/venv/bin/hermes` -> `"hermes"`,
/// `.../node_modules/@anthropic-ai/claude-code/cli.js` -> `"claude-code"`,
/// `.../Tern/omp/versions/19.4.7` -> `"omp"`).
fn extract_script_program(script_path: &str) -> Option<String> {
    let trimmed = script_path.trim().trim_matches(|c| c == '"' || c == '\'');
    if trimmed.is_empty() {
        return None;
    }
    const GENERIC_FILES: &[&str] = &[
        "cli", "main", "__main__", "index", "app", "run", "bin", "entry", "server", "start",
        "wrapper", "launcher", "script",
    ];
    const GENERIC_DIRS: &[&str] = &[
        "bin", "dist", "build", "out", "src", "lib", "pkg", "node_modules", "site-packages",
        "libexec", "venv", ".venv", "versions", "current", "local", "share", "usr", "opt",
        "homebrew", "cellar", "python", "python3", "scripts", "tools",
    ];

    let base = strip_program_ext(trimmed.rsplit(['/', '\\']).next().unwrap_or(""));
    if !base.is_empty()
        && !GENERIC_FILES.contains(&base.as_str())
        && !is_version_token(&base)
    {
        return Some(base);
    }
    // Generic entrypoint (e.g. `.../claude-code/cli.js`, `.../hermes_cli/main.py`) or
    // version-stamped binary (e.g. `.../omp/versions/19.4.7`, `.../claude/versions/2.1.70`):
    // walk up parent directories to find the package/tool name.
    for seg in trimmed.rsplit(['/', '\\']).skip(1) {
        let norm = seg.trim().trim_start_matches('@').to_ascii_lowercase();
        if norm.is_empty()
            || norm.starts_with('.')
            || norm.ends_with(':')
            || GENERIC_DIRS.contains(&norm.as_str())
            || is_version_token(&norm)
            || norm.starts_with("python3.")
            || norm.starts_with("cpython-")
            || norm.starts_with("node-v")
        {
            continue;
        }
        return Some(norm);
    }
    if !base.is_empty() { Some(base) } else { None }
}

fn is_plain_shell_name(raw: &str) -> bool {
    matches!(
        clean_program_token(raw).as_str(),
        "zsh"
            | "bash"
            | "rbash"
            | "git-bash"
            | "fish"
            | "sh"
            | "ash"
            | "dash"
            | "ksh"
            | "csh"
            | "tcsh"
            | "nu"
            | "nushell"
            | "pwsh"
            | "pwsh-preview"
            | "powershell"
            | "powershell_ise"
            | "cmd"
            | "elvish"
            | "xonsh"
            | "conhost"
            | "openconsole"
            | "mintty"
            | "login"
    )
}

/// Detect OSC 0/2 terminal titles left behind by AI coding agents after exiting back to a shell
/// (e.g. `"Antigravity"`, `"Antigravity CLI · ..."`, `"OC | Greeting"`, `"π - retty"`, `"✳ Claude Code"`).
fn title_belongs_to_exited_agent(raw_title: &str) -> bool {
    let trimmed = raw_title.trim();
    if trimmed.is_empty() {
        return false;
    }
    if trimmed.starts_with("OC |")
        || trimmed.starts_with("OC|")
        || trimmed.starts_with("π ")
        || trimmed.starts_with("π-")
        || trimmed.starts_with("π>")
        || trimmed == "π"
        || trimmed.starts_with("✳ ")
        || trimmed.starts_with("⠂ ")
        || trimmed.starts_with("⠐ ")
        || trimmed.starts_with("⠋ ")
        || trimmed.starts_with("⠙ ")
        || trimmed.starts_with("⠹ ")
        || trimmed.starts_with("⠸ ")
        || trimmed.starts_with("⠼ ")
        || trimmed.starts_with("⠴ ")
        || trimmed.starts_with("⠦ ")
        || trimmed.starts_with("⠧ ")
        || trimmed.starts_with("⠇ ")
        || trimmed.starts_with("⠏ ")
    {
        return true;
    }
    // Check leading token (before spaces, paths, `·`, `|`, `:`, `—`)
    let head = trimmed
        .split(|c: char| c.is_whitespace() || matches!(c, '·' | '|' | ':' | '—'))
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    matches!(
        head.as_str(),
        "antigravity"
            | "agy"
            | "claude"
            | "claude-code"
            | "codex"
            | "openai-codex"
            | "opencode"
            | "open-code"
            | "openclaw"
            | "hermes"
            | "hermes-agent"
            | "omp"
            | "oh-my-pi"
            | "pi-coding-agent"
            | "gemini"
            | "gemini-cli"
            | "amp"
            | "ampcode"
            | "cursor-agent"
            | "copilot"
            | "droid"
            | "grok"
            | "kiro"
            | "devin"
    )
}

fn title_matches_exited_program(raw_title: &str, prev_prog: &str, prev_disp: &str) -> bool {
    let trimmed = raw_title.trim();
    if trimmed.is_empty() {
        return false;
    }
    let head = trimmed
        .split(|c: char| c.is_whitespace() || matches!(c, '·' | '|' | ':' | '—'))
        .next()
        .unwrap_or("");
    (!prev_prog.is_empty() && head.eq_ignore_ascii_case(prev_prog))
        || (!prev_disp.is_empty() && head.eq_ignore_ascii_case(prev_disp))
}

fn is_interpreter_runtime(name: &str) -> bool {
    name == "python"
        || name.starts_with("python2")
        || name.starts_with("python3")
        || name == "pypy"
        || name == "pypy3"
        || matches!(
            name,
            "node" | "nodejs" | "bun" | "deno" | "ruby" | "perl" | "java" | "javaw" | "php" | "env"
        )
}

pub fn program_name(meta: Option<&BlockMeta>) -> String {
    let Some(m) = meta else { return String::new() };
    let script_prog = m.script.as_deref().and_then(extract_script_program);

    // 1. Explicit OSC 7501 `app` wins — unless it's a bare interpreter and `script` identifies a specific tool.
    if let Some(app) = m.app().filter(|a| !a.is_empty()) {
        let app_lc = app.to_ascii_lowercase();
        if !is_interpreter_runtime(&app_lc) {
            return app_lc;
        }
        if let Some(ref sp) = script_prog {
            return sp.clone();
        }
        return app_lc;
    }

    let proc = clean_program_token(m.process.as_deref().unwrap_or(""));
    let invoked = m
        .invoked_path
        .as_deref()
        .and_then(extract_script_program)
        .unwrap_or_default();
    let argv0 = m
        .argv0
        .as_deref()
        .map(|raw| {
            let tok = clean_program_token(raw);
            if (is_version_token(&tok) || tok.is_empty()) && (raw.contains('/') || raw.contains('\\')) {
                extract_script_program(raw).unwrap_or(tok)
            } else {
                tok
            }
        })
        .unwrap_or_default();
    let shells = [
        "zsh",
        "bash",
        "rbash",
        "git-bash",
        "fish",
        "sh",
        "ash",
        "dash",
        "ksh",
        "csh",
        "tcsh",
        "nu",
        "nushell",
        "pwsh",
        "pwsh-preview",
        "powershell",
        "powershell_ise",
        "cmd",
        "elvish",
        "xonsh",
        "conhost",
        "openconsole",
        "mintty",
        "login",
    ];

    // 2. Per Rex's official process spec: use the first of `script`, `argv0`, `invoked_path`, and `name`.
    //    (When `script` is present for python/node/ruby/etc., it carries the real CLI/agent name like `hermes`!)
    let resolved = if let Some(sp) = script_prog {
        sp
    } else if !argv0.is_empty()
        && argv0 != proc
        && !shells.contains(&proc.as_str())
        && !is_interpreter_runtime(&argv0)
        && !is_version_token(&argv0)
    {
        argv0
    } else if !invoked.is_empty()
        && invoked != proc
        && !shells.contains(&proc.as_str())
        && !is_interpreter_runtime(&invoked)
        && !is_version_token(&invoked)
    {
        invoked
    } else if !proc.is_empty() {
        proc
    } else if !argv0.is_empty() {
        argv0
    } else {
        invoked
    };

    // 3. Last-resort title inspection when still a generic interpreter runtime or versioned binary
    //    (e.g. `java -jar leaf.jar`, `python -m hermes_cli`, or `19.4.7` with `π > workspace`).
    if (is_interpreter_runtime(&resolved) || is_version_token(&resolved) || resolved.is_empty())
        && !m.title.is_empty()
    {
        let trimmed_title = m.title.trim_start();
        if trimmed_title.starts_with('π') {
            return "omp".into();
        }
        if trimmed_title.starts_with("OC | ") || trimmed_title.starts_with("OC |") {
            return "opencode".into();
        }
        let title_lc = m.title.to_ascii_lowercase();
        for tok in title_lc.split(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '_') {
            match tok {
                "leaf" | "leafmc" => return "leaf".into(),
                "omp" | "oh-my-pi" | "oh_my_pi" | "pi-coding-agent" | "pi_coding_agent" => {
                    return "omp".into();
                }
                "pi" => return "pi".into(),
                "hermes" | "hermes-agent" | "hermes-cli" | "hermes_cli" => return "hermes".into(),
                "claude" | "claude-code" => return "claude".into(),
                "codex" | "openai-codex" => return "codex".into(),
                "opencode" | "open-code" => return "opencode".into(),
                "openclaw" | "open-claw" | "clawdbot" | "moltbot" => return "openclaw".into(),
                "gemini" | "gemini-cli" => return "gemini".into(),
                "antigravity" | "agy" => return "antigravity".into(),
                "amp" | "ampcode" | "amp-code" | "amp-cli" => return "amp".into(),
                "cursor" | "cursor-agent" => return "cursor".into(),
                "copilot" | "github-copilot" | "copilot-cli" => return "copilot".into(),
                "crush" => return "crush".into(),
                "devin" => return "devin".into(),
                "droid" | "factory-droid" => return "droid".into(),
                "grok" | "grok-cli" => return "grok".into(),
                "kiro" | "kiro-cli" => return "kiro".into(),
                "mistral" | "mistral-vibe" | "vibe" | "vibe-cli" => return "mistral".into(),
                "mastra" => return "mastra".into(),
                "poolside" => return "poolside".into(),
                "prime-agent" | "prime_agent" => return "prime-agent".into(),
                "ollama" => return "ollama".into(),
                "jupyter" | "jupyterlab" => return "jupyter".into(),
                "vite" => return "vite".into(),
                "expo" => return "expo".into(),
                _ => {}
            }
        }
    }
    resolved
}

pub fn display_program(meta: Option<&BlockMeta>) -> String {
    match program_name(meta).as_str() {
        "claude" | "claude-code" => "Claude".into(),
        "codex" | "openai-codex" => "Codex".into(),
        "opencode" | "open-code" => "OpenCode".into(),
        "openclaw" | "open-claw" | "clawdbot" | "moltbot" => "OpenClaw".into(),
        "gemini" | "gemini-cli" => "Gemini".into(),
        "antigravity" | "agy" => "Antigravity".into(),
        "hermes" | "hermes-agent" | "hermes-cli" | "hermes_cli" => "Hermes".into(),
        "omp" | "oh-my-pi" | "oh_my_pi" => "omp".into(),
        "pi" | "pi-coding-agent" | "pi_coding_agent" => "Pi".into(),
        "amp" | "ampcode" | "amp-code" | "amp-cli" => "Amp".into(),
        "cursor" | "cursor-agent" => "Cursor".into(),
        "copilot" | "github-copilot" | "copilot-cli" => "Copilot".into(),
        "crush" => "Crush".into(),
        "devin" => "Devin".into(),
        "droid" | "factory-droid" => "Droid".into(),
        "grok" | "grok-cli" => "Grok".into(),
        "kiro" | "kiro-cli" => "Kiro".into(),
        "mistral" | "mistral-vibe" | "vibe" | "vibe-cli" => "Mistral".into(),
        "mastra" => "Mastra".into(),
        "poolside" | "poolside-icon" => "Poolside".into(),
        "prime-agent" | "prime_agent" => "Prime Agent".into(),
        "ollama" => "Ollama".into(),
        "nvim" | "neovim" => "Neovim".into(),
        "vim" => "Vim".into(),
        "python" | "python3" => "Python".into(),
        "node" => "Node".into(),
        "cargo" => "Cargo".into(),
        "leaf" | "leafmc" => "Leaf".into(),
        other => other.to_string(),
    }
}

pub fn custom_block_label(label: Option<&str>) -> Option<&str> {
    let trimmed = label?.trim();
    if trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("shell")
        || trimmed.eq_ignore_ascii_case("terminal")
        || trimmed.starts_with("Block ")
    {
        None
    } else {
        Some(trimmed)
    }
}

pub fn custom_window_label(win: &WindowView) -> Option<&str> {
    let trimmed = win.label.as_deref()?.trim();
    if trimmed.is_empty() || trimmed.starts_with("Window ") {
        None
    } else {
        Some(trimmed)
    }
}

/// Split a pane/tab title into `(primary_title, optional_gray_subtitle)` matching Rex's header style
/// (e.g. `("Antigravity", Some("~/proj/android_proj/Retty"))` or `("zsh", Some("~/proj"))`).
pub fn split_block_title_parts(
    custom_label: Option<&str>,
    meta: Option<&BlockMeta>,
) -> (String, Option<String>) {
    let pwd = pretty_path(meta.and_then(|m| m.pwd.as_deref())).map(trim_trailing_slash);
    if let Some(l) = custom_block_label(custom_label) {
        let sub = pwd.filter(|p| !l.contains(p));
        return (l.to_string(), sub);
    }
    let Some(m) = meta else {
        return ("Terminal".into(), None);
    };
    let disp_prog = display_program(Some(m));
    if let Some(t) = m.task_title() {
        let (head, tail) = split_inline_path(t, &disp_prog);
        let sub = tail.or_else(|| pwd.filter(|p| !head.contains(p)));
        return (head, sub);
    }
    let raw_title = m.title.trim();
    let stale_agent_title = m.foreground_is_plain_shell()
        && !m.has_active_program_status()
        && title_belongs_to_exited_agent(raw_title);
    if !raw_title.is_empty() && !stale_agent_title {
        if looks_like_path(raw_title) {
            let clean_path = trim_trailing_slash(
                pretty_path(Some(raw_title)).unwrap_or_else(|| raw_title.to_string()),
            );
            if !disp_prog.is_empty() {
                return (disp_prog, Some(clean_path));
            }
            return (clean_path, None);
        }
        let (head, tail) = split_inline_path(raw_title, &disp_prog);
        let sub = tail.or_else(|| pwd.filter(|p| !head.contains(p)));
        return (head, sub);
    }
    if !disp_prog.is_empty() {
        return (disp_prog, pwd);
    }
    ("Terminal".into(), pwd)
}

/// Split a tab title into `(primary, optional_gray_subtitle)` for Rex-style two-tone tab labels.
pub fn split_window_title_parts(
    win: &WindowView,
    meta: Option<&BlockMeta>,
) -> (String, Option<String>) {
    if let Some(l) = custom_window_label(win) {
        return (l.to_string(), None);
    }
    if let Some(t) = meta.and_then(|m| m.task_title()) {
        let disp = display_program(meta);
        return split_inline_path(t, &disp);
    }
    split_block_title_parts(None, meta)
}

fn trim_trailing_slash(mut s: String) -> String {
    while s.len() > 1 && (s.ends_with('/') || s.ends_with('\\')) && s != "~/" && s != "~\\" {
        s.pop();
    }
    s
}

fn looks_like_path(s: &str) -> bool {
    let t = s.trim();
    t == "~"
        || t.starts_with("~/")
        || t.starts_with("~\\")
        || t.starts_with('/')
        || (t.len() >= 3
            && t.as_bytes()[0].is_ascii_alphabetic()
            && t.as_bytes()[1] == b':'
            && (t.as_bytes()[2] == b'\\' || t.as_bytes()[2] == b'/'))
}

fn split_inline_path(raw: &str, display_prog: &str) -> (String, Option<String>) {
    let trimmed = raw.trim();
    // Look for a whitespace-delimited path token (e.g. `antigravity ~/proj/Retty/`, `zsh /tmp`, `user@host: ~/work`)
    let bytes = trimmed.as_bytes();
    for i in 0..bytes.len() {
        if bytes[i] == b' ' {
            let rest = trimmed[i + 1..].trim();
            if !rest.is_empty() && looks_like_path(rest) {
                let mut head = trimmed[..i].trim().trim_end_matches(':').trim().to_string();
                if !display_prog.is_empty() && head.eq_ignore_ascii_case(display_prog) {
                    head = display_prog.to_string();
                }
                if !head.is_empty() {
                    let clean_path = trim_trailing_slash(
                        pretty_path(Some(rest)).unwrap_or_else(|| rest.to_string()),
                    );
                    return (head, Some(clean_path));
                }
            }
        }
    }
    let head = if !display_prog.is_empty() && trimmed.eq_ignore_ascii_case(display_prog) {
        display_prog.to_string()
    } else {
        trimmed.to_string()
    };
    (head, None)
}

pub fn block_title_with_label(custom_label: Option<&str>, meta: Option<&BlockMeta>) -> String {
    if let Some(l) = custom_block_label(custom_label) {
        return l.to_string();
    }
    block_title(meta)
}

pub fn block_title(meta: Option<&BlockMeta>) -> String {
    let Some(m) = meta else { return "Terminal".into() };
    if let Some(t) = m.task_title() {
        return t.to_string();
    }
    let title = m.title.trim();
    let stale_agent_title = m.foreground_is_plain_shell()
        && !m.has_active_program_status()
        && title_belongs_to_exited_agent(title);
    if !title.is_empty() && !stale_agent_title {
        return title.to_string();
    }
    let prog = display_program(Some(m));
    if !prog.is_empty() {
        if let Some(dir) = pretty_path(m.pwd.as_deref()) {
            return format!("{prog} {dir}");
        }
        return prog;
    }
    "Terminal".into()
}

pub fn window_title(win: &WindowView, meta: Option<&BlockMeta>) -> String {
    if let Some(l) = custom_window_label(win) {
        return l.to_string();
    }
    if let Some(t) = meta.and_then(|m| m.task_title()) {
        return t.to_string();
    }
    let from_block = block_title(meta);
    if from_block != "Terminal" {
        from_block
    } else {
        "Terminal".to_string()
    }
}

pub fn now_epoch_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Parse an RFC3339 UTC/offset timestamp (e.g. `"2026-12-13T10:30:12.456Z"`) into epoch milliseconds.
pub fn parse_rfc3339_ms(s: &str) -> Option<u64> {
    let b = s.trim().as_bytes();
    if b.len() < 19 || b[4] != b'-' || b[7] != b'-' || (b[10] != b'T' && b[10] != b't' && b[10] != b' ') {
        return None;
    }
    let parse_u = |range: std::ops::Range<usize>| std::str::from_utf8(&b[range]).ok()?.parse::<i64>().ok();
    let year = parse_u(0..4)?;
    let month = parse_u(5..7)?;
    let day = parse_u(8..10)?;
    let hour = parse_u(11..13)?;
    let min = parse_u(14..16)?;
    let sec = parse_u(17..19)?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    // Howard Hinnant's civil-from-days algorithm (UTC days since 1970-01-01)
    let y = year - if month <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = month + if month > 2 { -3 } else { 9 };
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;

    let mut idx = 19;
    let mut frac_ms: i64 = 0;
    if idx < b.len() && b[idx] == b'.' {
        idx += 1;
        let start = idx;
        while idx < b.len() && b[idx].is_ascii_digit() {
            idx += 1;
        }
        let digits = std::str::from_utf8(&b[start..idx]).ok()?;
        let mut padded = digits.chars().take(3).collect::<String>();
        while padded.len() < 3 {
            padded.push('0');
        }
        frac_ms = padded.parse::<i64>().unwrap_or(0);
    }

    let mut tz_offset_sec: i64 = 0;
    if idx < b.len() && (b[idx] == b'+' || b[idx] == b'-') {
        let sign = if b[idx] == b'+' { 1 } else { -1 };
        let rest = std::str::from_utf8(&b[idx + 1..]).ok()?;
        let (th, tm) = rest.split_once(':').unwrap_or((rest, "0"));
        if let (Ok(h), Ok(m)) = (th.parse::<i64>(), tm.parse::<i64>()) {
            tz_offset_sec = sign * (h * 3600 + m * 60);
        }
    }

    let total_secs = days * 86_400 + hour * 3600 + min * 60 + sec - tz_offset_sec;
    if total_secs < 0 {
        None
    } else {
        Some((total_secs as u64) * 1000 + frac_ms.max(0) as u64)
    }
}

pub fn format_relative_time(ts_ms: u64, now_ms: u64, zh: bool) -> String {
    if ts_ms == 0 {
        return String::new();
    }
    let diff_s = now_ms.saturating_sub(ts_ms) / 1000;
    if diff_s < 15 {
        if zh { "刚刚".into() } else { "now".into() }
    } else if diff_s < 60 {
        if zh { format!("{diff_s}秒前") } else { format!("{diff_s}s") }
    } else if diff_s < 3600 {
        let m = diff_s / 60;
        if zh { format!("{m}分钟前") } else { format!("{m}m") }
    } else if diff_s < 86_400 {
        let h = diff_s / 3600;
        if zh { format!("{h}小时前") } else { format!("{h}h") }
    } else {
        let d = diff_s / 86_400;
        if zh { format!("{d}天前") } else { format!("{d}d") }
    }
}

fn sort_herdr_addr(a: &str, b: &str) -> std::cmp::Ordering {
    let num = |s: &str| -> Option<u64> { s.strip_prefix('t')?.parse::<u64>().ok() };
    match (num(a), num(b)) {
        (Some(na), Some(nb)) => na.cmp(&nb),
        _ => a.cmp(b),
    }
}

async fn run_herdr_terminal_stream(
    running_hosts: Arc<Mutex<HashMap<String, RunningHost>>>,
    host_id: String,
    block_id: String,
    state: Arc<LiveTerminalState>,
    default_theme: Arc<RwLock<TerminalThemeSpec>>,
    mut cancel_rx: watch::Receiver<bool>,
) {
    let mut attempts = 0u32;
    loop {
        if *cancel_rx.borrow() {
            return;
        }
        let runtime = {
            let guard = running_hosts.lock().await;
            guard.get(&host_id).and_then(|rh| match &rh.driver {
                HostDriver::Herdr(rt) => Some(rt.clone()),
                _ => None,
            })
        };
        let Some(rt) = runtime else {
            state.set_status(StreamStatus::Ended);
            return;
        };
        let client = rt.client.lock().await.clone();
        let Some(client) = client else {
            state.set_status(StreamStatus::Connecting);
            tokio::select! {
                _ = sleep(Duration::from_millis(350)) => continue,
                _ = cancel_rx.changed() => return,
            }
        };

        let (cols, rows) = state.desired_size().unwrap_or_else(|| {
            (
                state.remote_cols.lock().map(|c| *c).unwrap_or(100),
                state.remote_rows.lock().map(|r| *r).unwrap_or(32),
            )
        });
        let display = default_theme.read().ok().map(|t| *t);

        match client.attach_terminal(&block_id, cols, rows, 2000, display).await {
            Ok(mut attached) => {
                attempts = 0;
                let ch = attached.channel;
                rt.attached_channels.lock().await.insert(block_id.clone(), ch);
                let init_cols = attached.terminal.cols.max(2);
                let init_rows = attached.terminal.rows.max(2);
                if let Ok(mut rc) = state.remote_cols.lock() {
                    *rc = init_cols;
                }
                if let Ok(mut rr) = state.remote_rows.lock() {
                    *rr = init_rows;
                }
                if let Ok(mut vt) = state.vt.lock() {
                    let (cw, ch) = state.desired_cell_px();
                    vt.resize(init_cols, init_rows, cw, ch);
                    if let Some(d) = display {
                        vt.set_default_colors(d.fg, d.bg, d.cursor);
                    }
                }
                state.bump_stream_gen();
                state.set_status(StreamStatus::Live);

                let mut ended_cleanly = false;
                let mut pacer = RenderPacer::new();
                loop {
                    let flush_deadline = pacer.next_deadline();
                    tokio::select! {
                        _ = cancel_rx.changed() => {
                            client.send_close(ch);
                            rt.attached_channels.lock().await.remove(&block_id);
                            return;
                        }
                        _ = async {
                            if let Some(dl) = flush_deadline {
                                tokio::time::sleep_until(dl).await;
                            } else {
                                std::future::pending::<()>().await;
                            }
                        } => {
                            pacer.on_tick(&state);
                        }
                        pkt = attached.rx.recv() => {
                            match pkt {
                                Some(ChannelPacket::Data(bytes)) => {
                                    let mut drained_packets = 1usize;
                                    let mut drained_bytes = bytes.len();
                                    let mut pending_resize: Option<(u16, u16)> = None;
                                    let mut stream_closed = false;

                                    if let Ok(mut vt) = state.vt.lock() {
                                        vt.write(&bytes);
                                        if let Some(clip) = vt.take_clipboard_write() {
                                            state.push_clipboard_write(clip);
                                        }
                                        while drained_packets < STREAM_DRAIN_MAX_PACKETS
                                            && drained_bytes < STREAM_DRAIN_MAX_BYTES
                                        {
                                            match attached.rx.try_recv() {
                                                Ok(ChannelPacket::Data(more)) => {
                                                    drained_packets += 1;
                                                    drained_bytes += more.len();
                                                    vt.write(&more);
                                                    if let Some(clip) = vt.take_clipboard_write() {
                                                        state.push_clipboard_write(clip);
                                                    }
                                                }
                                                Ok(ChannelPacket::Resize { cols: c, rows: r }) => {
                                                    pending_resize = Some((c, r));
                                                    break;
                                                }
                                                Ok(ChannelPacket::Close(_)) => {
                                                    stream_closed = true;
                                                    break;
                                                }
                                                Err(_) => break,
                                            }
                                        }
                                        if let Some((c, r)) = pending_resize {
                                            let c = c.max(2);
                                            let r = r.max(2);
                                            if let Ok(mut rc) = state.remote_cols.lock() {
                                                *rc = c;
                                            }
                                            if let Ok(mut rr) = state.remote_rows.lock() {
                                                *rr = r;
                                            }
                                            let (cw, ch) = state.desired_cell_px();
                                            vt.resize(c, r, cw, ch);
                                        }
                                    }

                                    let force_flush = pending_resize.is_some() || stream_closed;
                                    pacer.on_output(&state, force_flush);
                                    if stream_closed {
                                        ended_cleanly = true;
                                        break;
                                    }
                                }
                                Some(ChannelPacket::Resize { cols: c, rows: r }) => {
                                    let c = c.max(2);
                                    let r = r.max(2);
                                    if let Ok(mut rc) = state.remote_cols.lock() {
                                        *rc = c;
                                    }
                                    if let Ok(mut rr) = state.remote_rows.lock() {
                                        *rr = r;
                                    }
                                    if let Ok(mut vt) = state.vt.lock() {
                                        let (cw, ch) = state.desired_cell_px();
                                        vt.resize(c, r, cw, ch);
                                    }
                                    pacer.on_output(&state, true);
                                }
                                Some(ChannelPacket::Close(_)) => {
                                    pacer.on_output(&state, true);
                                    ended_cleanly = true;
                                    break;
                                }
                                None => break,
                            }
                        }
                    }
                }

                rt.attached_channels.lock().await.remove(&block_id);
                if ended_cleanly {
                    state.set_status(StreamStatus::Ended);
                    return;
                }
                state.set_status(StreamStatus::Reconnecting("herdr-core reconnecting…".into()));
            }
            Err(e) => {
                let msg = e.to_string();
                if msg.contains("not_found") || msg.contains("finished") {
                    state.set_status(StreamStatus::Ended);
                    return;
                }
                state.set_status(StreamStatus::Reconnecting(msg));
            }
        }

        let wait = Duration::from_millis((400u64 << attempts.min(4)).min(5_000));
        attempts = attempts.saturating_add(1);
        tokio::select! {
            _ = sleep(wait) => {}
            _ = cancel_rx.changed() => return,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::herdr::client::local_herdr_available;

    #[test]
    fn live_local_herdr_core_backend_workspace_lifecycle() {
        if !local_herdr_available() {
            eprintln!("skipping live local herdr-core Backend test (not installed)");
            return;
        }

        let host_id = format!("test-hc-{}", uuid::Uuid::new_v4().simple());
        let cfg = AppConfig {
            hosts: vec![HostConfig {
                id: host_id.clone(),
                label: "Local HC Test".into(),
                url: "local://".into(),
                backup_url: None,
                backend: HostBackend::HerdrCore,
                jump_host: None,
                jump_hops: Vec::new(),
                ssh_password: None,
                icon: None,
                allow_duplicate: false,
            }],
            ..AppConfig::default()
        };

        let backend = Backend::start(cfg, crate::theme::Theme::REX_DARK.terminal_spec());

        // 1. Wait for host to come online and populate existing local herdr-core terminals
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let mut online = false;
        while std::time::Instant::now() < deadline {
            let snaps = backend.snapshots();
            if let Some(h) = snaps.iter().find(|h| h.config.id == host_id) {
                if h.status == ConnStatus::Online {
                    online = true;
                    break;
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert!(online, "expected local herdr-core host to become Online");

        let before_blocks: HashSet<String> = backend
            .snapshots()
            .into_iter()
            .find(|h| h.config.id == host_id)
            .map(|h| h.blocks.keys().cloned().collect())
            .unwrap_or_default();

        // 2. Create a new Session on local herdr-core -> spawns a new terminal
        backend.send(HostCommand::NewSession {
            host_id: host_id.clone(),
            label: Some("TestHC".into()),
            shell: None,
        });

        let mut new_sid = None;
        let mut new_bid = None;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            if let Some(h) = backend.snapshots().into_iter().find(|h| h.config.id == host_id) {
                if let Some(s) = h.sessions.iter().find(|s| s.label == "TestHC") {
                    if let Some(v) = h.views.get(&s.session_id) {
                        if let Some(b) = v.windows.first().and_then(|w| w.terminal_blocks().first().copied()) {
                            new_sid = Some(s.session_id.clone());
                            new_bid = Some(b.block_id.clone());
                            break;
                        }
                    }
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        let sid = new_sid.expect("expected new herdr-core session to be created");
        let bid = new_bid.expect("expected new herdr-core terminal block");
        assert!(!before_blocks.contains(&bid));

        // 3. Attach live terminal stream, send ResizeBlock + WriteBlock, verify libghostty-vt output
        let term_state = backend.ensure_terminal(&host_id, &sid, &bid);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            if term_state.status() == StreamStatus::Live {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(40));
        }
        assert_eq!(term_state.status(), StreamStatus::Live);

        backend.send(HostCommand::ResizeBlock {
            host_id: host_id.clone(),
            session_id: sid.clone(),
            block_id: bid.clone(),
            cols: 90,
            rows: 26,
            cell_w: 8,
            cell_h: 16,
        });
        if cfg!(windows) {
            std::thread::sleep(std::time::Duration::from_millis(600));
        }
        backend.send(HostCommand::WriteBlock {
            host_id: host_id.clone(),
            session_id: sid.clone(),
            block_id: bid.clone(),
            text: "echo BACKEND_HERDR_OK\r".into(),
        });

        let mut saw_output = false;
        let deadline = std::time::Instant::now()
            + std::time::Duration::from_secs(if cfg!(windows) { 10 } else { 5 });
        while std::time::Instant::now() < deadline {
            if term_state.snapshot_frame().plain_text().contains("BACKEND_HERDR_OK") {
                saw_output = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert!(saw_output, "expected libghostty-vt to render BACKEND_HERDR_OK");

        // 4. Split the pane horizontally -> creates second terminal in same window
        backend.send(HostCommand::SplitBlock {
            host_id: host_id.clone(),
            session_id: sid.clone(),
            anchor_block_id: bid.clone(),
            direction: "horizontal".into(),
            shell: None,
        });

        let mut split_bid = None;
        let mut win_id = None;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            if let Some(h) = backend.snapshots().into_iter().find(|h| h.config.id == host_id) {
                if let Some(v) = h.views.get(&sid) {
                    if let Some(w) = v.windows.first() {
                        let blocks = w.terminal_blocks();
                        if blocks.len() == 2 {
                            win_id = Some(w.window_id.clone());
                            split_bid = blocks.iter().find(|b| b.block_id != bid).map(|b| b.block_id.clone());
                            break;
                        }
                    }
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        let wid = win_id.expect("expected 2-pane split window");
        let _sbid = split_bid.expect("expected second pane in split");

        // 5. Zoom + unzoom works on herdr-core split pane
        backend.send(HostCommand::ZoomBlock {
            host_id: host_id.clone(),
            session_id: sid.clone(),
            block_id: bid.clone(),
        });
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        let mut zoomed = false;
        while std::time::Instant::now() < deadline {
            if let Some(h) = backend.snapshots().into_iter().find(|h| h.config.id == host_id) {
                if h.views
                    .get(&sid)
                    .and_then(|v| v.windows.first())
                    .and_then(|w| w.zoomed_block_id.as_deref())
                    == Some(bid.as_str())
                {
                    zoomed = true;
                    break;
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(30));
        }
        assert!(zoomed, "expected ZoomBlock to zoom pane on herdr-core");

        // 6. Close the entire window -> kills & removes BOTH test terminals cleanly
        backend.send(HostCommand::CloseWindow {
            host_id: host_id.clone(),
            session_id: sid.clone(),
            window_id: wid,
        });
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            if let Some(h) = backend.snapshots().into_iter().find(|h| h.config.id == host_id) {
                if !h.views.contains_key(&sid) {
                    break;
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        // Give async kill_and_rm RPCs a moment to finish on daemon and clean up test layout
        std::thread::sleep(std::time::Duration::from_millis(300));
        HerdrHostLayout::remove_host(&host_id);
    }

    #[test]
    fn live_local_rex_and_remote_discovery() {
        #[cfg(unix)]
        let sock_exists = crate::rex::transport::discover_local_rex_socket()
            .map(|p| p.exists())
            .unwrap_or(false);
        #[cfg(not(unix))]
        let sock_exists = false;
        let local_rex_exists = sock_exists
            || std::process::Command::new("rex")
                .arg("--version")
                .output()
                .map(|o| o.status.success())
                .unwrap_or(false);
        if !local_rex_exists {
            eprintln!("skipping live_local_rex_and_remote_discovery: local rex not installed/running");
            return;
        }
        let rex_id = format!("test-rex-{}", uuid::Uuid::new_v4().simple());
        let hc_id = format!("test-hc-disc-{}", uuid::Uuid::new_v4().simple());
        let mut hosts = vec![HostConfig {
            id: rex_id.clone(),
            label: "Local Rex Test".into(),
            url: "local://".into(),
            backup_url: None,
            backend: HostBackend::Rex,
            jump_host: None,
            jump_hops: Vec::new(),
            ssh_password: None,
            icon: None,
            allow_duplicate: false,
        }];
        if local_herdr_available() {
            hosts.push(HostConfig {
                id: hc_id.clone(),
                label: "Local HC Disc".into(),
                url: "local://".into(),
                backup_url: None,
                backend: HostBackend::HerdrCore,
                jump_host: None,
                jump_hops: Vec::new(),
                ssh_password: None,
                icon: None,
                allow_duplicate: false,
            });
        }
        let cfg = AppConfig {
            hosts,
            ..AppConfig::default()
        };
        let backend = Backend::start(cfg, crate::theme::Theme::REX_DARK.terminal_spec());

        // Wait for local Rex (and local herdr-core if installed) to come online
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(6);
        let mut rex_online = false;
        let mut hc_online = !local_herdr_available();
        while std::time::Instant::now() < deadline {
            let snaps = backend.snapshots();
            if snaps.iter().any(|h| h.config.id == rex_id && h.status == ConnStatus::Online) {
                rex_online = true;
            }
            if snaps.iter().any(|h| h.config.id == hc_id && h.status == ConnStatus::Online) {
                hc_online = true;
            }
            if rex_online && hc_online {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert!(rex_online, "expected local Rex to come online");
        assert!(hc_online, "expected local herdr-core to come online");

        // Trigger remote discovery across local Rex + local herdr-core + ~/.ssh/config
        backend.send(HostCommand::DiscoverRemotes { from_host_id: None });
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            if !backend.is_discovering() && !backend.discovered_remotes().is_empty() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        let discovered = backend.discovered_remotes();
        println!(
            "Discovered {} remotes: {:?}",
            discovered.len(),
            discovered
                .iter()
                .map(|r| format!("{} ({} via {:?} from {})", r.label, r.url, r.jump_host, r.source_label))
                .collect::<Vec<_>>()
        );
        HerdrHostLayout::remove_host(&hc_id);
        assert!(
            !discovered.is_empty(),
            "expected DiscoverRemotes to discover remotes from Rex / herdr-core / ~/.ssh/config"
        );
    }

    #[test]
    fn normalizes_pwd_escapes_paths_and_encodes_bracketed_paste() {
        assert_eq!(
            normalize_pwd_path("file://my-mac/Users/zfu/My%20Proj/Retty").as_deref(),
            Some("/Users/zfu/My Proj/Retty")
        );
        assert_eq!(
            normalize_pwd_path("file:///C:/Users/zfu/My%20App").as_deref(),
            Some("C:/Users/zfu/My App")
        );
        assert_eq!(normalize_pwd_path("  /tmp/work  ").as_deref(), Some("/tmp/work"));
        assert_eq!(normalize_pwd_path("   "), None);

        assert_eq!(
            format_paths_for_terminal(
                &[
                    "/Users/zfu/Desktop/shot 1.png".to_string(),
                    "/tmp/a(b).jpg".to_string(),
                ],
                false
            ),
            r"/Users/zfu/Desktop/shot\ 1.png /tmp/a\(b\).jpg"
        );
        assert_eq!(
            format_paths_for_terminal(
                &[
                    r"C:\Users\zfu\Desktop\my shot.png".to_string(),
                    r"C:\tmp\plain.png".to_string(),
                ],
                true
            ),
            r#""C:\Users\zfu\Desktop\my shot.png" C:\tmp\plain.png"#
        );

        assert_eq!(encode_bracketed_paste("hello", false), b"hello");
        assert_eq!(
            encode_bracketed_paste("a\x1b[201~b", true),
            b"\x1b[200~ab\x1b[201~"
        );
    }

    #[test]
    fn resolves_script_invoked_path_and_multiword_argv0_programs() {
        // Real Rex foreground metadata for Hermes running inside a Python venv
        let hermes = BlockMeta {
            process: Some("python3.11".into()),
            invoked_path: Some("/Users/zfu/.hermes/hermes-agent/venv/bin/python3".into()),
            argv0: Some("/Users/zfu/.hermes/hermes-agent/venv/bin/python3".into()),
            script: Some("/Users/zfu/.hermes/hermes-agent/venv/bin/hermes".into()),
            ..Default::default()
        };
        assert_eq!(program_name(Some(&hermes)), "hermes");
        assert_eq!(display_program(Some(&hermes)), "Hermes");

        // Generic entrypoint (`cli.js` / `main.py`) recovers parent package name
        let claude_node = BlockMeta {
            process: Some("node".into()),
            script: Some("/usr/local/lib/node_modules/@anthropic-ai/claude-code/cli.js".into()),
            ..Default::default()
        };
        assert_eq!(program_name(Some(&claude_node)), "claude-code");

        // Multi-word argv0 (e.g. `npm run b` under node)
        let npm_run = BlockMeta {
            process: Some("node".into()),
            argv0: Some("npm run b".into()),
            ..Default::default()
        };
        assert_eq!(program_name(Some(&npm_run)), "npm");

        // Symlinked binary via invoked_path (e.g. rustc -> rustup)
        let rustc = BlockMeta {
            process: Some("rustup".into()),
            invoked_path: Some("/opt/homebrew/bin/rustc".into()),
            ..Default::default()
        };
        assert_eq!(program_name(Some(&rustc)), "rustc");

        // Bare java running Leaf detected via title
        let leaf_java = BlockMeta {
            process: Some("java".into()),
            title: "Leaf 1.21.4".into(),
            ..Default::default()
        };
        assert_eq!(program_name(Some(&leaf_java)), "leaf");

        // Version-stamped omp binary (`19.4.7` under `Tern/omp/versions/19.4.7`) with `π > ...` title
        let omp_versioned_path = BlockMeta {
            process: Some("19.4.7".into()),
            invoked_path: Some(
                "/Users/zfu/Library/Application Support/Tern/omp/versions/19.4.7".into(),
            ),
            ..Default::default()
        };
        assert_eq!(program_name(Some(&omp_versioned_path)), "omp");

        let omp_title_only = BlockMeta {
            process: Some("19.4.7".into()),
            title: "π > workspace".into(),
            ..Default::default()
        };
        assert_eq!(program_name(Some(&omp_title_only)), "omp");

        let claude_versioned = BlockMeta {
            process: Some("2.1.70".into()),
            invoked_path: Some("/Users/zfu/.local/share/claude/versions/2.1.70".into()),
            ..Default::default()
        };
        assert_eq!(program_name(Some(&claude_versioned)), "claude");
    }

    #[test]
    fn splits_pane_title_into_bold_primary_and_gray_subtitle() {
        let agy = BlockMeta {
            process: Some("antigravity".into()),
            title: "antigravity ~/proj/android_proj/Retty/".into(),
            pwd: Some("/Users/zfu/proj/android_proj/Retty".into()),
            ..Default::default()
        };
        assert_eq!(
            split_block_title_parts(None, Some(&agy)),
            ("Antigravity".into(), Some("~/proj/android_proj/Retty".into()))
        );

        let shell_empty_title = BlockMeta {
            process: Some("zsh".into()),
            pwd: Some("~/proj/android_proj/Retty/".into()),
            ..Default::default()
        };
        assert_eq!(
            split_block_title_parts(None, Some(&shell_empty_title)),
            ("zsh".into(), Some("~/proj/android_proj/Retty".into()))
        );

        let oc = BlockMeta {
            process: Some("opencode".into()),
            title: "OC | SSH support for rex".into(),
            ..Default::default()
        };
        assert_eq!(
            split_block_title_parts(None, Some(&oc)),
            ("OC | SSH support for rex".into(), None)
        );

        // After exiting an agent (e.g. `agy`, `opencode`, `pi`) back to `zsh`, stale OSC titles
        // and leftover `idle`/`done` OSC 7501 status records must NOT keep the old agent icon/title.
        let exited_agy = BlockMeta {
            process: Some("zsh".into()),
            argv0: Some("-zsh".into()),
            title: "Antigravity ~/proj/android_proj/retty/videos".into(),
            pwd: Some("/Users/zfu/proj/android_proj/retty/videos".into()),
            statuses: vec![ProgramStatus {
                id: Some("agy".into()),
                state: "idle".into(),
                app: Some("antigravity".into()),
                effective_app: Some("antigravity".into()),
                title: Some("Antigravity CLI · videos".into()),
                ..Default::default()
            }],
            ..Default::default()
        };
        assert_eq!(program_name(Some(&exited_agy)), "zsh");
        assert_eq!(
            split_block_title_parts(None, Some(&exited_agy)),
            ("zsh".into(), Some("~/proj/android_proj/retty/videos".into()))
        );
        assert_eq!(
            block_title(Some(&exited_agy)),
            "zsh ~/proj/android_proj/retty/videos"
        );

        let exited_oc = BlockMeta {
            process: Some("zsh".into()),
            title: "OC | Greeting".into(),
            pwd: Some("/Users/zfu/proj/retty".into()),
            ..Default::default()
        };
        assert_eq!(program_name(Some(&exited_oc)), "zsh");
        assert_eq!(
            split_block_title_parts(None, Some(&exited_oc)),
            ("zsh".into(), Some("~/proj/retty".into()))
        );

        // Legitimate custom/shell OSC title while in zsh must still be preserved.
        let custom_shell = BlockMeta {
            process: Some("zsh".into()),
            title: "dev-server".into(),
            pwd: Some("/Users/zfu/proj/retty".into()),
            ..Default::default()
        };
        assert_eq!(
            split_block_title_parts(None, Some(&custom_shell)),
            ("dev-server".into(), Some("~/proj/retty".into()))
        );
    }

    #[test]
    fn peer_client_summary_and_block_owner_resolution() {
        let rex_peer = PeerClientInfo {
            client_id: "client:abc".into(),
            name: Some("Rex".into()),
            label: Some("zfu-macbook-pro".into()),
            platform: Some("macos".into()),
            kind: Some("app".into()),
        };
        assert_eq!(rex_peer.display_summary(), "Rex (zfu-macbook-pro · macOS)");

        let retty_win = PeerClientInfo {
            client_id: "client:win".into(),
            name: Some("Retty".into()),
            label: Some("zfu-PC".into()),
            platform: Some("windows".into()),
            kind: Some("app".into()),
        };
        assert_eq!(retty_win.display_summary(), "Retty (zfu-PC · Windows)");

        let retty_android_coerced = PeerClientInfo {
            client_id: "client:and".into(),
            name: Some("Retty".into()),
            label: Some("Oppo Pad mini · Android".into()),
            platform: Some("other".into()),
            kind: Some("app".into()),
        };
        assert_eq!(
            retty_android_coerced.display_summary(),
            "Retty (Oppo Pad mini · Android)"
        );

        let retty_android_native = PeerClientInfo {
            client_id: "client:and2".into(),
            name: Some("Retty".into()),
            label: Some("Oppo Pad mini · Android".into()),
            platform: Some("android".into()),
            kind: Some("app".into()),
        };
        assert_eq!(
            retty_android_native.display_summary(),
            "Retty (Oppo Pad mini · Android)"
        );

        let mut snap = HostSnapshot::new(HostConfig::local_default());
        snap.self_client_id = Some("client:self".into());
        snap.clients.insert("client:abc".into(), rex_peer);

        let make_view = |owner: Option<&str>| SessionView {
            session_id: Some("s1".into()),
            windows: vec![crate::rex::protocol::WindowView {
                window_id: "w1".into(),
                layers: vec![crate::rex::protocol::Layer {
                    layer_id: Some("l1".into()),
                    kind: "tiled".into(),
                    blocks: vec![crate::rex::protocol::BlockInfo {
                        block_id: "b1".into(),
                        flavor: Some("terminal".into()),
                        owner: owner.map(str::to_string),
                        ..Default::default()
                    }],
                    ..Default::default()
                }],
                ..Default::default()
            }],
            ..Default::default()
        };

        snap.views.insert("s1".into(), make_view(Some("client:abc")));
        assert_eq!(
            snap.block_peer_owner_label("s1", "b1").as_deref(),
            Some("Rex (zfu-macbook-pro · macOS)")
        );

        // Self-owned block returns None
        snap.views.insert("s1".into(), make_view(Some("client:self")));
        assert_eq!(snap.block_peer_owner_label("s1", "b1"), None);

        // herdr-core human-readable peer string passes through directly
        snap.views.insert("s1".into(), make_view(Some("Retty (zfu-PC · Windows)")));
        assert_eq!(
            snap.block_peer_owner_label("s1", "b1").as_deref(),
            Some("Retty (zfu-PC · Windows)")
        );
    }

    #[test]
    fn rex_focus_clears_completed_done_status_while_keeping_blocked_questions() {
        let mut meta = BlockMeta {
            session_id: "s1".into(),
            unseen: true,
            statuses: vec![ProgramStatus {
                id: Some("agent".into()),
                state: "done".into(),
                app: Some("claude".into()),
                updated_at: "2026-12-15T19:00:00Z".into(),
                ..Default::default()
            }],
            ..Default::default()
        };

        // Focusing clears `done` -> `idle` (`top_status() == None`) and clears `unseen`
        assert!(meta.acknowledge_done_on_focus());
        assert_eq!(meta.top_status(), None);
        assert_eq!(meta.primary_status().map(|s| s.state.as_str()), Some("idle"));
        assert!(!meta.unseen);

        // Re-fetching the exact same `done` record from Rex server keeps it cleared
        meta.statuses = vec![ProgramStatus {
            id: Some("agent".into()),
            state: "done".into(),
            app: Some("claude".into()),
            updated_at: "2026-12-15T19:00:00Z".into(),
            ..Default::default()
        }];
        meta.apply_seen_done_mask();
        assert_eq!(meta.top_status(), None);

        // A brand-new completion timestamp shows `done` again
        meta.statuses = vec![ProgramStatus {
            id: Some("agent".into()),
            state: "done".into(),
            app: Some("claude".into()),
            updated_at: "2026-12-15T19:05:00Z".into(),
            ..Default::default()
        }];
        meta.apply_seen_done_mask();
        assert_eq!(meta.top_status().map(|s| s.state.as_str()), Some("done"));

        // Focusing a `blocked` (question/approval) record keeps `blocked` intact!
        meta.statuses = vec![ProgramStatus {
            id: Some("agent".into()),
            state: "blocked".into(),
            app: Some("claude".into()),
            updated_at: "2026-12-15T19:06:00Z".into(),
            ..Default::default()
        }];
        meta.apply_seen_done_mask();
        meta.unseen = true;
        assert!(meta.acknowledge_done_on_focus());
        assert_eq!(meta.top_status().map(|s| s.state.as_str()), Some("blocked"));
        assert!(!meta.unseen);
    }

    #[test]
    fn detects_server_not_installed_errors_without_matching_auth_or_network_errors() {
        assert!(is_server_not_installed_error(
            "SSH ssh://hk: rex was not found on this machine"
        ));
        assert!(is_server_not_installed_error(
            "SSH ssh://hk: herdr-core was not found on this machine"
        ));
        assert!(is_server_not_installed_error(
            "SSH ssh://hk:\nherdr-core/hc not found on remote PATH"
        ));
        assert!(is_server_not_installed_error(
            "Could not find local `hc` or `herdr-core` binary"
        ));
        assert!(is_server_not_installed_error(
            "rex was not found on this machine (local)"
        ));

        assert!(!is_server_not_installed_error(
            "SSH ssh://hk:\nPermission denied (publickey,password)."
        ));
        assert!(!is_server_not_installed_error(
            "SSH ssh://hk:\nssh: connect to host hk port 22: Connection refused"
        ));
        assert!(!is_server_not_installed_error(
            "SSH ssh://hk:\nssh: Could not resolve hostname hk: nodename nor servname provided"
        ));
        assert!(!is_server_not_installed_error(
            "SSH ssh://hk:\nHost key verification failed."
        ));
    }

    #[test]
    fn append_install_log_chunk_strips_ansi_and_collapses_cr_progress() {
        let mut log = String::new();
        append_install_log_chunk(&mut log, b"\x1b[32mDownloading\x1b[0m...\n");
        append_install_log_chunk(&mut log, b"  10% ###\r  50% #######\r 100% #########\n");
        append_install_log_chunk(&mut log, b"\x1b]0;title\x07Done!\r\n");
        assert_eq!(log, "Downloading...\n 100% #########\nDone!\n");
    }

    #[test]
    fn ssh_install_commands_cover_rex_and_herdr_non_interactive_unix_and_windows() {
        let (rex_unix, rex_win) = ssh_install_commands_for_backend(HostBackend::Rex);
        assert!(rex_unix.contains("pkgs.superlogical.com/rex/install.sh"));
        assert!(rex_unix.contains("--user"));
        assert!(rex_win.contains("Superlogical.RexServer"));

        let (hc_unix, hc_win) = ssh_install_commands_for_backend(HostBackend::HerdrCore);
        assert!(hc_unix.contains("releases.herdr.dev/core/install.sh"));
        assert!(hc_win.contains("releases.herdr.dev/core/install.ps1"));
    }

    #[test]
    fn host_metrics_in_memory_cache_survives_offline_and_clears_when_disabled() {
        let mut cfg = AppConfig::default();
        cfg.hosts.clear();
        cfg.host_metrics_style = "bars".to_string();
        let backend = Backend::start(cfg, crate::theme::Theme::REX_DARK.terminal_spec());

        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        let sample = crate::host_metrics::HostMetrics {
            cpu_percent: 42,
            mem_percent: 68,
            cpu_cores: Some(8),
            mem_used_bytes: Some(16 * 1024 * 1024 * 1024),
            mem_total_bytes: Some(24 * 1024 * 1024 * 1024),
            load_avg_1m: Some(1.5),
            updated_at_ms: now_ms,
        };
        backend
            .metrics_cache
            .lock()
            .unwrap()
            .insert("h1".to_string(), sample.clone());

        assert_eq!(backend.cached_metrics_for_host("h1"), Some(sample));

        // Disabling metrics immediately clears the in-memory cache
        backend.set_host_metrics_enabled(false);
        assert_eq!(backend.cached_metrics_for_host("h1"), None);
        assert!(backend.metrics_cache.lock().unwrap().is_empty());
    }
}
