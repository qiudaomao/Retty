//! Host-side discovery and incremental JSONL tailing across all Retty transports
//! (`local://`, `herdr-core` `machine.exec`, and `ssh://` via `russh` / OpenSSH).

use crate::agent_chat::model::{
    AgentConversationSnapshot, AgentKind, AgentSessionCandidate, AgentUsageSummary, QuotaWindow,
};
use crate::agent_chat::parser::parse_transcript;
use crate::state::host::Backend;
use anyhow::{anyhow, Context, Result};
use base64::Engine as _;
use serde::Deserialize;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const MAX_LOCAL_INITIAL_BYTES: usize = 12_000_000;
const MAX_INITIAL_BYTES: usize = 4_000_000;
const MAX_CHUNK_BYTES: usize = 4_000_000;
const MAX_CACHED_BUFFER_BYTES: usize = 16_000_000;
const QUOTA_CACHE_TTL: Duration = Duration::from_secs(60 * 60);
const AGY_USAGE_PROBE_COOLDOWN: Duration = Duration::from_secs(5 * 60);

/// In-memory incremental tail cache keyed by `(host_id, session_path)`, plus a sticky
/// per-`(host_id, AgentKind)` cache of scraped subscription quota windows (`5h`, `7d`) so
/// values captured from `/usage`, `/status`, or `agy usage --json` remain visible in the bar.
#[derive(Default)]
pub struct TranscriptTailCache {
    entries: Mutex<HashMap<(String, String), CachedTranscript>>,
    quotas: Mutex<HashMap<(String, AgentKind), CachedQuota>>,
    agy_probe_state: Mutex<HashMap<String, AgyProbeState>>,
}

#[derive(Clone)]
struct AgyProbeState {
    last_probed_at: Instant,
    last_activity_sig: String,
}

#[derive(Clone, Default)]
struct CachedTranscript {
    byte_offset: u64,
    buffer: String,
}

#[derive(Clone)]
struct CachedQuota {
    plan_label: Option<String>,
    quota_windows: Vec<QuotaWindow>,
    cost_label: Option<String>,
    updated_at: Instant,
}

impl TranscriptTailCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn clear_for_host(&self, host_id: &str) {
        if let Ok(mut guard) = self.entries.lock() {
            guard.retain(|(h, _), _| h != host_id);
        }
        if let Ok(mut guard) = self.quotas.lock() {
            guard.retain(|(h, _), _| h != host_id);
        }
        if let Ok(mut guard) = self.agy_probe_state.lock() {
            guard.remove(host_id);
        }
    }

    pub fn reset_path(&self, host_id: &str, session_path: &str) {
        if let Ok(mut guard) = self.entries.lock() {
            guard.remove(&(host_id.to_string(), session_path.to_string()));
        }
    }

    /// Store freshly probed quota windows (e.g. from background `agy usage --json`).
    pub fn store_quota(
        &self,
        host_id: &str,
        agent: AgentKind,
        plan_label: Option<String>,
        quota_windows: Vec<QuotaWindow>,
    ) {
        if agent == AgentKind::Unknown || quota_windows.is_empty() {
            return;
        }
        if let Ok(mut guard) = self.quotas.lock() {
            let key = (host_id.to_string(), agent);
            let existing_cost = guard.get(&key).and_then(|c| c.cost_label.clone());
            let existing_plan = guard.get(&key).and_then(|c| c.plan_label.clone());
            guard.insert(
                key,
                CachedQuota {
                    plan_label: plan_label.or(existing_plan),
                    quota_windows,
                    cost_label: existing_cost,
                    updated_at: Instant::now(),
                },
            );
        }
    }

    fn claim_agy_probe_slot(&self, host_id: &str, activity_sig: &str, is_working: bool) -> bool {
        let Ok(mut guard) = self.agy_probe_state.lock() else {
            return false;
        };
        if let Some(prev) = guard.get(host_id) {
            // Turn-driven + 5-minute cooldown:
            // - Never re-poll while idle with no new turn completed.
            // - Never re-poll mid-turn; wait until the turn settles.
            // - Always enforce at least 5 minutes between calls per host.
            if is_working
                || prev.last_activity_sig == activity_sig
                || prev.last_probed_at.elapsed() < AGY_USAGE_PROBE_COOLDOWN
            {
                return false;
            }
        }
        guard.insert(
            host_id.to_string(),
            AgyProbeState {
                last_probed_at: Instant::now(),
                last_activity_sig: activity_sig.to_string(),
            },
        );
        true
    }

    /// Persist freshly scraped `5h` / `7d` quota windows (and plan badge) for `(host_id, agent)`,
    /// or backfill them from the cache when the `/usage` TUI screen is no longer open.
    pub fn merge_and_cache_quota(
        &self,
        host_id: &str,
        agent: AgentKind,
        usage: &mut Option<AgentUsageSummary>,
    ) {
        if agent == AgentKind::Unknown {
            return;
        }
        let key = (host_id.to_string(), agent);
        let Ok(mut guard) = self.quotas.lock() else {
            return;
        };

        let has_fresh_quota = usage
            .as_ref()
            .is_some_and(|u| !u.quota_windows.is_empty());

        if has_fresh_quota {
            if let Some(u) = usage.as_ref() {
                guard.insert(
                    key,
                    CachedQuota {
                        plan_label: u.plan_label.clone(),
                        quota_windows: u.quota_windows.clone(),
                        cost_label: u.cost_label.clone(),
                        updated_at: Instant::now(),
                    },
                );
            }
            return;
        }

        if let Some(cached) = guard.get(&key) {
            if cached.updated_at.elapsed() <= QUOTA_CACHE_TTL && !cached.quota_windows.is_empty() {
                let target = usage.get_or_insert_with(AgentUsageSummary::default);
                if target.plan_label.is_none() {
                    target.plan_label = cached.plan_label.clone();
                }
                if target.cost_label.is_none() {
                    target.cost_label = cached.cost_label.clone();
                }
                for qw in &cached.quota_windows {
                    if !target.quota_windows.iter().any(|w| w.label == qw.label) {
                        target.quota_windows.push(qw.clone());
                    }
                }
            }
        }
    }
}

/// Non-blocking, turn-driven background probe of `agy usage --json`:
/// - Runs once when an Antigravity chat pane first loads on a host.
/// - Afterward, only re-probes once a turn completes AND at least 5 minutes have elapsed.
/// - Zero background calls while idle.
pub fn spawn_agy_usage_probe_if_needed(
    backend: &Arc<Backend>,
    cache: &Arc<TranscriptTailCache>,
    host_id: &str,
    active_model: Option<&str>,
    activity_sig: &str,
    is_working: bool,
) {
    if !cache.claim_agy_probe_slot(host_id, activity_sig, is_working) {
        return;
    }
    let backend = backend.clone();
    let cache = cache.clone();
    let host_id = host_id.to_string();
    let model_owned = active_model.map(String::from);

    tokio::spawn(async move {
        let json_opt: Option<String> = {
            #[cfg(not(any(target_os = "ios", target_os = "android")))]
            if backend.is_local_host(&host_id) {
                run_local_agy_usage_json().await
            } else if backend.rex_fs_anchor(&host_id).is_some_and(|(_, _, _, direct)| direct) {
                None
            } else {
                let script = r#"PATH="$HOME/.local/bin:/usr/local/bin:/opt/homebrew/bin:$PATH" agy usage --json 2>/dev/null"#;
                match backend.exec_host_shell(&host_id, script, &[], 8, 128 * 1024).await {
                    Ok((0, stdout)) if !stdout.is_empty() => {
                        let s = String::from_utf8_lossy(&stdout).into_owned();
                        if s.trim().is_empty() { None } else { Some(s) }
                    }
                    _ => None,
                }
            }
            #[cfg(any(target_os = "ios", target_os = "android"))]
            {
                if backend.rex_fs_anchor(&host_id).is_some_and(|(_, _, _, direct)| direct) {
                    None
                } else {
                    let script = r#"PATH="$HOME/.local/bin:/usr/local/bin:/opt/homebrew/bin:$PATH" agy usage --json 2>/dev/null"#;
                    match backend.exec_host_shell(&host_id, script, &[], 8, 128 * 1024).await {
                        Ok((0, stdout)) if !stdout.is_empty() => {
                            let s = String::from_utf8_lossy(&stdout).into_owned();
                            if s.trim().is_empty() { None } else { Some(s) }
                        }
                        _ => None,
                    }
                }
            }
        };

        if let Some(json) = json_opt {
            if let Some(windows) =
                crate::agent_chat::parse_agy_usage_json(&json, model_owned.as_deref())
            {
                cache.store_quota(&host_id, AgentKind::Agy, None, windows);
            }
        }
    });
}

#[cfg(not(any(target_os = "ios", target_os = "android")))]
async fn run_local_agy_usage_json() -> Option<String> {
    let mut candidates: Vec<std::path::PathBuf> = Vec::new();
    if let Some(home) = dirs::home_dir() {
        #[cfg(target_os = "windows")]
        {
            candidates.push(home.join(".local").join("bin").join("agy.exe"));
        }
        #[cfg(not(target_os = "windows"))]
        {
            candidates.push(home.join(".local").join("bin").join("agy"));
        }
    }
    #[cfg(target_os = "macos")]
    {
        candidates.push(std::path::PathBuf::from("/opt/homebrew/bin/agy"));
        candidates.push(std::path::PathBuf::from("/usr/local/bin/agy"));
    }
    let bin = candidates
        .into_iter()
        .find(|p| p.exists())
        .unwrap_or_else(|| std::path::PathBuf::from("agy"));

    let mut cmd = tokio::process::Command::new(bin);
    cmd.args(["usage", "--json"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    #[cfg(target_os = "windows")]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let out = tokio::time::timeout(Duration::from_secs(8), cmd.output())
        .await
        .ok()?
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8_lossy(&out.stdout).into_owned();
    if s.trim().is_empty() {
        None
    } else {
        Some(s)
    }
}

/// Discover Claude Code, Codex, and Antigravity (`agy`) transcript sessions on `host_id`,
/// disambiguating multiple concurrent sessions in the same directory using exact CWD,
/// pane title, and live terminal screen fingerprints.
///
/// Transport dispatch:
/// - **Local desktop (macOS / Windows / Linux):** Pure-Rust `std::fs` scan (zero shell or Python dependency).
/// - **Direct Rex WebSocket (`ws://` / `wss://` / `http(s)://`, e.g. Tailscale):** Native Rex rev-13 `list_dir` + `download_begin` (zero SSH).
/// - **Remote Windows (`RemoteOs::Windows`):** PowerShell `-EncodedCommand` over SSH / `herdr-core`.
/// - **Remote POSIX (Linux / macOS):** `sh` + `python3`/`python` over SSH / `herdr-core` (with Rex WebSocket fallback).
pub async fn discover_host_sessions(
    backend: &Arc<Backend>,
    host_id: &str,
    cwd: Option<&str>,
    agent_hint: AgentKind,
    pane_title: Option<&str>,
    screen_fingerprints: &[String],
) -> Result<Vec<AgentSessionCandidate>> {
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    if backend.is_local_host(host_id) {
        let cwd_owned = cwd.map(String::from);
        let title_owned = pane_title.map(String::from);
        let fps = screen_fingerprints.to_vec();
        return tokio::task::spawn_blocking(move || {
            let Some(home) = dirs::home_dir() else {
                return Ok(Vec::new());
            };
            Ok(discover_local_sessions_in_home(
                &home,
                cwd_owned.as_deref(),
                agent_hint,
                title_owned.as_deref(),
                &fps,
            ))
        })
        .await
        .map_err(|e| anyhow!("Local session discovery task failed: {e}"))?;
    }

    // Direct WebSocket / Tailscale Rex host (ws://, wss://, http://, https://) -> zero SSH!
    if let Some((base_url, sid, bid, true)) = backend.rex_fs_anchor(host_id) {
        return discover_rex_ws_sessions(
            &backend.rex_fs,
            host_id,
            &base_url,
            &sid,
            &bid,
            cwd,
            agent_hint,
            pane_title,
            screen_fingerprints,
        )
        .await;
    }

    let is_windows_remote = backend.host_remote_os(host_id) == crate::shells::RemoteOs::Windows
        || cwd.is_some_and(looks_like_windows_path);
    if is_windows_remote {
        let win_res = discover_remote_windows_sessions(
            backend,
            host_id,
            cwd,
            agent_hint,
            pane_title,
            screen_fingerprints,
        )
        .await;
        return match win_res {
            Ok(v) => Ok(v),
            Err(err) => {
                if let Some((base_url, sid, bid, _)) = backend.rex_fs_anchor(host_id) {
                    discover_rex_ws_sessions(
                        &backend.rex_fs,
                        host_id,
                        &base_url,
                        &sid,
                        &bid,
                        cwd,
                        agent_hint,
                        pane_title,
                        screen_fingerprints,
                    )
                    .await
                } else {
                    Err(err)
                }
            }
        };
    }

    let cwd_arg = cwd.unwrap_or("");
    let hint_arg = match agent_hint {
        AgentKind::Unknown => "",
        other => other.as_str(),
    };
    let title_arg = pane_title.unwrap_or("");
    let fp_json = serde_json::to_string(screen_fingerprints).unwrap_or_else(|_| "[]".to_string());
    let shell_res = backend
        .exec_host_shell(
            host_id,
            DISCOVER_SESSIONS_SH,
            &[cwd_arg, hint_arg, title_arg, &fp_json],
            12,
            512 * 1024,
        )
        .await;
    let (code, stdout) = match shell_res {
        Ok(pair) => pair,
        Err(err) => {
            if let Some((base_url, sid, bid, _)) = backend.rex_fs_anchor(host_id) {
                return discover_rex_ws_sessions(
                    &backend.rex_fs,
                    host_id,
                    &base_url,
                    &sid,
                    &bid,
                    cwd,
                    agent_hint,
                    pane_title,
                    screen_fingerprints,
                )
                .await;
            }
            if let Ok(win) = discover_remote_windows_sessions(
                backend,
                host_id,
                cwd,
                agent_hint,
                pane_title,
                screen_fingerprints,
            )
            .await
            {
                return Ok(win);
            }
            return Err(err);
        }
    };
    if code != 0 && stdout.is_empty() {
        if let Some((base_url, sid, bid, _)) = backend.rex_fs_anchor(host_id) {
            return discover_rex_ws_sessions(
                &backend.rex_fs,
                host_id,
                &base_url,
                &sid,
                &bid,
                cwd,
                agent_hint,
                pane_title,
                screen_fingerprints,
            )
            .await;
        }
        if let Ok(win) = discover_remote_windows_sessions(
            backend,
            host_id,
            cwd,
            agent_hint,
            pane_title,
            screen_fingerprints,
        )
        .await
        {
            return Ok(win);
        }
        return Err(anyhow!("Session discovery failed on host (exit {code})"));
    }
    let text = String::from_utf8_lossy(&stdout);
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    let list: Vec<AgentSessionCandidate> =
        serde_json::from_str(trimmed).with_context(|| {
            let preview: String = trimmed.chars().take(200).collect();
            format!("Failed to parse discovered sessions JSON: {preview}")
        })?;
    Ok(list)
}

#[derive(Deserialize)]
struct TailResponse {
    file_bytes: u64,
    #[serde(default)]
    reset: bool,
    #[serde(default)]
    data_b64: String,
}

/// Incrementally tail `session_path` on `host_id` and parse into a normalized conversation snapshot.
pub async fn fetch_transcript_snapshot(
    backend: &Arc<Backend>,
    cache: &TranscriptTailCache,
    host_id: &str,
    session_id: &str,
    session_path: &str,
    agent: AgentKind,
    fallback_title: &str,
    is_working: bool,
    force_reload: bool,
) -> Result<AgentConversationSnapshot> {
    let key = (host_id.to_string(), session_path.to_string());
    let prev_offset = if force_reload {
        cache.reset_path(host_id, session_path);
        0
    } else {
        cache
            .entries
            .lock()
            .ok()
            .and_then(|g| g.get(&key).map(|c| c.byte_offset))
            .unwrap_or(0)
    };

    let (file_bytes, reset, chunk_text) = {
        #[cfg(not(any(target_os = "ios", target_os = "android")))]
        let local_result = if backend.is_local_host(host_id) {
            let path_owned = session_path.to_string();
            Some(
                tokio::task::spawn_blocking(move || {
                    tail_local_file(
                        &path_owned,
                        prev_offset,
                        MAX_LOCAL_INITIAL_BYTES,
                        MAX_LOCAL_INITIAL_BYTES,
                    )
                })
                .await
                .map_err(|e| anyhow!("Local transcript tail task failed: {e}"))??,
            )
        } else {
            None
        };
        #[cfg(any(target_os = "ios", target_os = "android"))]
        let local_result: Option<(u64, bool, String)> = None;

        if let Some(res) = local_result {
            res
        } else if let Some((base_url, sid, bid, true)) = backend.rex_fs_anchor(host_id) {
            tail_rex_ws_file(
                &backend.rex_fs,
                host_id,
                &base_url,
                &sid,
                &bid,
                session_path,
                prev_offset,
                MAX_INITIAL_BYTES,
            )
            .await?
        } else if backend.host_remote_os(host_id) == crate::shells::RemoteOs::Windows
            || looks_like_windows_path(session_path)
        {
            match tail_remote_windows_file(
                backend,
                host_id,
                session_path,
                prev_offset,
                MAX_INITIAL_BYTES,
                MAX_CHUNK_BYTES,
            )
            .await
            {
                Ok(v) => v,
                Err(err) => {
                    if let Some((base_url, sid, bid, _)) = backend.rex_fs_anchor(host_id) {
                        tail_rex_ws_file(
                            &backend.rex_fs,
                            host_id,
                            &base_url,
                            &sid,
                            &bid,
                            session_path,
                            prev_offset,
                            MAX_INITIAL_BYTES,
                        )
                        .await?
                    } else {
                        return Err(err);
                    }
                }
            }
        } else {
            let offset_str = prev_offset.to_string();
            let max_init_str = MAX_INITIAL_BYTES.to_string();
            let max_chunk_str = MAX_CHUNK_BYTES.to_string();

            let shell_res = backend
                .exec_host_shell(
                    host_id,
                    TAIL_TRANSCRIPT_SH,
                    &[session_path, &offset_str, &max_init_str, &max_chunk_str],
                    12,
                    MAX_CHUNK_BYTES * 2,
                )
                .await;
            match shell_res {
                Ok((0, stdout)) => {
                    let resp: TailResponse = serde_json::from_slice(&stdout)
                        .context("Failed to decode transcript tail response")?;

                    let chunk = if resp.data_b64.is_empty() {
                        String::new()
                    } else {
                        let bytes = base64::engine::general_purpose::STANDARD
                            .decode(resp.data_b64.trim())
                            .context("Failed to decode base64 transcript chunk")?;
                        String::from_utf8_lossy(&bytes).into_owned()
                    };
                    (resp.file_bytes, resp.reset, chunk)
                }
                other => {
                    if let Some((base_url, sid, bid, _)) = backend.rex_fs_anchor(host_id) {
                        tail_rex_ws_file(
                            &backend.rex_fs,
                            host_id,
                            &base_url,
                            &sid,
                            &bid,
                            session_path,
                            prev_offset,
                            MAX_INITIAL_BYTES,
                        )
                        .await?
                    } else {
                        match other {
                            Ok((code, _)) => {
                                return Err(anyhow!(
                                    "Transcript read failed (exit {code}) for {session_path}"
                                ));
                            }
                            Err(e) => return Err(e),
                        }
                    }
                }
            }
        }
    };

    let full_text = {
        let mut guard = cache
            .entries
            .lock()
            .map_err(|_| anyhow!("Transcript cache lock poisoned"))?;
        let entry = guard.entry(key).or_default();
        if reset || prev_offset == 0 {
            if reset || file_bytes >= entry.byte_offset {
                entry.buffer = chunk_text;
                entry.byte_offset = file_bytes;
            }
        } else if entry.byte_offset == prev_offset {
            if !chunk_text.is_empty() {
                if !entry.buffer.is_empty() && !entry.buffer.ends_with('\n') {
                    entry.buffer.push('\n');
                }
                entry.buffer.push_str(&chunk_text);
                // Keep memory bounded on ultra-long sessions by trimming oldest lines cleanly
                if entry.buffer.len() > MAX_CACHED_BUFFER_BYTES {
                    let trim_at = entry.buffer.len() - MAX_CACHED_BUFFER_BYTES;
                    if let Some(nl) = entry.buffer[trim_at..].find('\n') {
                        entry.buffer.drain(..trim_at + nl + 1);
                    }
                }
            }
            entry.byte_offset = file_bytes;
        } else if file_bytes > entry.byte_offset && prev_offset < entry.byte_offset && !chunk_text.is_empty() {
            // A concurrent tail already appended up to `entry.byte_offset`; only append the
            // strictly newer bytes beyond `entry.byte_offset` so lines are never duplicated.
            let overlap = (entry.byte_offset - prev_offset) as usize;
            if overlap < chunk_text.len() && chunk_text.is_char_boundary(overlap) {
                let tail_slice = &chunk_text[overlap..];
                if !tail_slice.is_empty() {
                    if !entry.buffer.is_empty() && !entry.buffer.ends_with('\n') {
                        entry.buffer.push('\n');
                    }
                    entry.buffer.push_str(tail_slice);
                    if entry.buffer.len() > MAX_CACHED_BUFFER_BYTES {
                        let trim_at = entry.buffer.len() - MAX_CACHED_BUFFER_BYTES;
                        if let Some(nl) = entry.buffer[trim_at..].find('\n') {
                            entry.buffer.drain(..trim_at + nl + 1);
                        }
                    }
                }
                entry.byte_offset = file_bytes;
            }
        }
        entry.buffer.clone()
    };

    Ok(parse_transcript(
        agent,
        session_id,
        session_path,
        fallback_title,
        &full_text,
        file_bytes,
        is_working,
    ))
}

/// Downscale raw image bytes to a crisp JPEG thumbnail for fast mobile carousel rendering.
pub fn encode_thumbnail_jpeg(raw_bytes: &[u8], max_dim: u32) -> Result<(Vec<u8>, u32, u32)> {
    let img = image::load_from_memory(raw_bytes).context("Unsupported image format")?;
    let max_d = max_dim.clamp(64, 1024);
    let thumb = if img.width() > max_d || img.height() > max_d {
        img.thumbnail(max_d, max_d)
    } else {
        img
    };
    let (w, h) = (thumb.width(), thumb.height());
    let rgb = thumb.to_rgb8();
    let mut out = std::io::Cursor::new(Vec::new());
    let mut enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 78);
    enc.encode_image(&rgb)
        .context("Failed to encode JPEG thumbnail")?;
    Ok((out.into_inner(), w, h))
}

/// POSIX shell wrapper invoking python3 to discover Claude Code, Codex, and Antigravity (`agy`) sessions.
/// Args: `$1 = cwd`, `$2 = agent_hint` (`claude` | `codex` | `agy` | `""`), `$3 = pane_title`, `$4 = screen_fingerprints_json`.
const DISCOVER_SESSIONS_SH: &str = r##"
PY="$(command -v python3 || command -v python)"
[ -n "$PY" ] || exit 127
"$PY" - "$1" "$2" "$3" "$4" <<'PYEOF'
import glob, json, os, sqlite3, sys
from urllib.parse import unquote

cwd_in = (sys.argv[1] or "").strip() if len(sys.argv) > 1 else ""
hint = (sys.argv[2] or "").strip().lower() if len(sys.argv) > 2 else ""
pane_title_in = (sys.argv[3] or "").strip() if len(sys.argv) > 3 else ""
fp_raw = (sys.argv[4] or "[]").strip() if len(sys.argv) > 4 else "[]"
try:
    fingerprints = [
        " ".join(str(x).split()).lower()
        for x in json.loads(fp_raw)
        if isinstance(x, str) and len(x.strip()) >= 6
    ][:12]
except Exception:
    fingerprints = []

home = os.path.expanduser("~")

def norm_path(p):
    if not p:
        return ""
    p = p.strip()
    if p.startswith("file://"):
        rest = p[7:]
        slash = rest.find("/")
        if slash != -1:
            after_host = unquote(rest[slash + 1:])
            if len(after_host) >= 2 and after_host[0].isalpha() and after_host[1] == ":":
                p = after_host
            else:
                p = "/" + after_host
        else:
            p = unquote(rest)
    if p == "~":
        p = home
    elif p.startswith("~/"):
        p = os.path.join(home, p[2:])
    return os.path.normpath(p).rstrip("/")

target_cwd = norm_path(cwd_in)

def cwd_match_rank(cand_cwd):
    c = norm_path(cand_cwd)
    if not target_cwd or not c:
        return 0
    if c == target_cwd:
        return 2  # exact match
    if target_cwd.startswith(c + "/") or c.startswith(target_cwd + "/"):
        return 1  # ancestor / child match
    return 0

def norm_title(s):
    if not s:
        return ""
    s = s.lstrip("✳✻✽✢•·▸▶❯> ")
    return " ".join(s.split()).lower()

target_title = norm_title(pane_title_in)

def clean_title(s, limit=64):
    if not s:
        return ""
    if "<USER_REQUEST>" in s:
        s = s.split("<USER_REQUEST>", 1)[1]
        if "</USER_REQUEST>" in s:
            s = s.split("</USER_REQUEST>", 1)[0]
    for line in s.splitlines():
        t = line.strip()
        if t and not t.startswith("<"):
            return (t[:limit-1] + "…") if len(t) > limit else t
    return ""

def extract_tail_plain_text(path, max_bytes=65536):
    """Read the tail of a JSONL transcript and decode JSON strings to plain normalized text
    so CJK characters, escaped quotes, and newlines match live terminal screen fingerprints."""
    try:
        sz = os.path.getsize(path)
        with open(path, "rb") as fh:
            if sz > max_bytes:
                fh.seek(sz - max_bytes)
                raw = fh.read(max_bytes)
                nl = raw.find(b"\n")
                if nl != -1:
                    raw = raw[nl + 1:]
            else:
                raw = fh.read()
        text = raw.decode("utf-8", errors="replace")
        chunks = []
        for line in text.splitlines():
            line = line.strip()
            if not line.startswith("{"):
                continue
            try:
                obj = json.loads(line)
            except Exception:
                continue
            # Collect human-visible strings recursively (depth-limited)
            stack = [(obj, 0)]
            while stack:
                cur, depth = stack.pop()
                if depth > 4:
                    continue
                if isinstance(cur, str):
                    if 4 <= len(cur) <= 12000:
                        chunks.append(cur)
                elif isinstance(cur, dict):
                    for k, v in cur.items():
                        if k in ("encrypted_content", "signature", "raw_summary"):
                            continue
                        stack.append((v, depth + 1))
                elif isinstance(cur, list):
                    for item in cur[:30]:
                        stack.append((item, depth + 1))
        return " ".join(" ".join(chunks).split()).lower()
    except Exception:
        return ""

results = []
seen_paths = set()

# 1. Claude Code (~/.claude/projects/*/*.jsonl)
if not hint or hint == "claude":
    cfiles = glob.glob(os.path.join(home, ".claude", "projects", "*", "*.jsonl"))
    cfiles.sort(key=lambda p: os.path.getmtime(p) if os.path.exists(p) else 0, reverse=True)
    for f in cfiles[:40]:
        try:
            st = os.stat(f)
            if st.st_size == 0:
                continue
            title = ""
            fcwd = ""
            with open(f, "r", encoding="utf-8", errors="replace") as fh:
                for i, line in enumerate(fh):
                    if i > 60:
                        break
                    line = line.strip()
                    if not line.startswith("{"):
                        continue
                    try:
                        o = json.loads(line)
                    except Exception:
                        continue
                    if not fcwd and isinstance(o.get("cwd"), str) and o["cwd"]:
                        fcwd = o["cwd"]
                    t = o.get("type")
                    if t == "ai-title" and isinstance(o.get("aiTitle"), str) and o["aiTitle"].strip():
                        title = o["aiTitle"].strip()
                    elif t == "user" and not title and not o.get("isMeta") and not o.get("isSidechain"):
                        msg = o.get("message") or {}
                        c = msg.get("content")
                        if isinstance(c, str):
                            title = clean_title(c)
                        elif isinstance(c, list):
                            for b in c:
                                if isinstance(b, dict) and b.get("type") == "text":
                                    title = clean_title(b.get("text", ""))
                                    if title:
                                        break
            rank = cwd_match_rank(fcwd)
            if rank == 0 and target_cwd:
                enc = target_cwd.replace("/", "-").replace("_", "-").replace(".", "-")
                parent = os.path.basename(os.path.dirname(f))
                if parent == enc or parent == target_cwd.replace("/", "-"):
                    rank = 2
            sid = os.path.splitext(os.path.basename(f))[0]
            seen_paths.add(f)
            results.append({
                "id": sid,
                "agent": "claude",
                "path": f,
                "title": title or "Claude Code",
                "cwd": fcwd or None,
                "modified_ms": int(st.st_mtime * 1000),
                "file_bytes": st.st_size,
                "cwd_match": rank > 0,
                "_cwd_rank": rank,
            })
        except Exception:
            continue

# 2. Codex (~/.codex/sessions/*/*/*/*.jsonl)
if not hint or hint == "codex":
    xfiles = glob.glob(os.path.join(home, ".codex", "sessions", "*", "*", "*", "*.jsonl"))
    xfiles.sort(key=lambda p: os.path.getmtime(p) if os.path.exists(p) else 0, reverse=True)
    for f in xfiles[:35]:
        try:
            st = os.stat(f)
            if st.st_size == 0:
                continue
            title = ""
            fcwd = ""
            sid = os.path.splitext(os.path.basename(f))[0]
            with open(f, "r", encoding="utf-8", errors="replace") as fh:
                for i, line in enumerate(fh):
                    if i > 80:
                        break
                    line = line.strip()
                    if not line.startswith("{"):
                        continue
                    try:
                        o = json.loads(line)
                    except Exception:
                        continue
                    t = o.get("type")
                    p = o.get("payload") if isinstance(o.get("payload"), dict) else {}
                    if t == "session_meta":
                        if not fcwd and isinstance(p.get("cwd"), str):
                            fcwd = p["cwd"]
                        if isinstance(p.get("id"), str) and p["id"]:
                            sid = p["id"]
                    elif t == "event_msg" and p.get("type") == "user_message" and not title:
                        title = clean_title(p.get("message") or p.get("text") or "")
                    elif t == "response_item" and p.get("type") == "message" and p.get("role") == "user" and not title:
                        c = p.get("content")
                        if isinstance(c, list):
                            for b in c:
                                if isinstance(b, dict) and b.get("type") in ("input_text", "text"):
                                    cand = clean_title(b.get("text", ""))
                                    if cand and not cand.startswith("# AGENTS.md"):
                                        title = cand
                                        break
                    elif t == "message" and o.get("role") == "user" and not title:
                        c = o.get("content")
                        if isinstance(c, list):
                            for b in c:
                                if isinstance(b, dict) and isinstance(b.get("text"), str):
                                    cand = clean_title(b["text"])
                                    if cand:
                                        title = cand
                                        break
            rank = cwd_match_rank(fcwd)
            seen_paths.add(f)
            results.append({
                "id": sid,
                "agent": "codex",
                "path": f,
                "title": title or "Codex",
                "cwd": fcwd or None,
                "modified_ms": int(st.st_mtime * 1000),
                "file_bytes": st.st_size,
                "cwd_match": rank > 0,
                "_cwd_rank": rank,
            })
        except Exception:
            continue

# 3. Antigravity CLI (agy)
if not hint or hint == "agy":
    agy_roots = [
        os.path.join(home, ".gemini", "antigravity-cli"),
        os.path.join(home, ".gemini", "antigravity"),
    ]
    meta_by_id = {}
    subagent_ids = set()
    for root in agy_roots:
        db = os.path.join(root, "conversation_summaries.db")
        if not os.path.isfile(db):
            continue
        try:
            con = sqlite3.connect(f"file:{db}?mode=ro", uri=True, timeout=2.0)
            cur = con.cursor()
            rows = cur.execute(
                "SELECT conversation_id, title, workspace_uris, parent_conversation_id "
                "FROM conversation_summaries ORDER BY last_modified_time DESC LIMIT 200"
            ).fetchall()
            con.close()
            for cid, t, uris_raw, parent in rows:
                if parent:
                    subagent_ids.add(cid)
                    continue
                ws_list = []
                if isinstance(uris_raw, str) and uris_raw.strip().startswith("["):
                    try:
                        ws_list = json.loads(uris_raw)
                    except Exception:
                        pass
                meta_by_id[cid] = (t or "", ws_list)
        except Exception:
            pass
        # Also read history.jsonl tail so recent conversations missing from SQLite still get workspace CWD.
        hist_file = os.path.join(root, "history.jsonl")
        if os.path.isfile(hist_file):
            try:
                hsz = os.path.getsize(hist_file)
                with open(hist_file, "rb") as hfh:
                    if hsz > 512 * 1024:
                        hfh.seek(hsz - 512 * 1024)
                        hraw = hfh.read(512 * 1024)
                        nl = hraw.find(b"\n")
                        if nl != -1:
                            hraw = hraw[nl + 1:]
                    else:
                        hraw = hfh.read()
                for hline in reversed(hraw.decode("utf-8", errors="replace").splitlines()):
                    hline = hline.strip()
                    if not hline.startswith("{"):
                        continue
                    try:
                        ho = json.loads(hline)
                    except Exception:
                        continue
                    hcid = ho.get("conversationId") or ""
                    hws = ho.get("workspace") or ""
                    if hcid and hws:
                        prev_t, prev_ws = meta_by_id.get(hcid, ("", []))
                        if hws not in prev_ws:
                            prev_ws = [hws] + list(prev_ws)
                            meta_by_id[hcid] = (prev_t, prev_ws)
            except Exception:
                pass

    afiles = []
    for root in agy_roots:
        afiles.extend(glob.glob(os.path.join(root, "brain", "*", ".system_generated", "logs", "transcript.jsonl")))
    afiles.sort(key=lambda p: os.path.getmtime(p) if os.path.exists(p) else 0, reverse=True)
    for f in afiles[:60]:
        if f in seen_paths:
            continue
        try:
            st = os.stat(f)
            if st.st_size == 0:
                continue
            brain_dir = os.path.dirname(os.path.dirname(os.path.dirname(f)))
            cid = os.path.basename(brain_dir)
            if cid in subagent_ids:
                continue
            title, ws_list = meta_by_id.get(cid, ("", []))
            fcwd = ""
            best_rank = 0
            for u in ws_list:
                nu = norm_path(u)
                if not fcwd and nu:
                    fcwd = nu
                r = cwd_match_rank(nu)
                if r > best_rank:
                    best_rank = r
                    fcwd = nu
            if not title:
                is_subagent_file = False
                with open(f, "r", encoding="utf-8", errors="replace") as fh:
                    for i, line in enumerate(fh):
                        if i > 20:
                            break
                        try:
                            o = json.loads(line)
                        except Exception:
                            continue
                        if i == 0 and o.get("type") == "SYSTEM_MESSAGE":
                            is_subagent_file = True
                            break
                if is_subagent_file:
                    continue
                with open(f, "r", encoding="utf-8", errors="replace") as fh:
                    for i, line in enumerate(fh):
                        if i > 20:
                            break
                        try:
                            o = json.loads(line)
                        except Exception:
                            continue
                        if o.get("type") == "USER_INPUT":
                            title = clean_title(o.get("content", ""))
                            if title:
                                break
            seen_paths.add(f)
            results.append({
                "id": cid,
                "agent": "agy",
                "path": f,
                "title": title or "Antigravity",
                "cwd": fcwd or None,
                "modified_ms": int(st.st_mtime * 1000),
                "file_bytes": st.st_size,
                "cwd_match": best_rank > 0,
                "_cwd_rank": best_rank,
            })
        except Exception:
            continue

# Pre-sort by (agent match, cwd_rank, mtime) so we inspect the most plausible 18 candidates
# against the pane's live terminal screen fingerprints + title.
results.sort(
    key=lambda r: (
        1 if (hint and r["agent"] == hint) else 0,
        r["_cwd_rank"],
        r["modified_ms"],
    ),
    reverse=True,
)

for idx, r in enumerate(results):
    score = 0
    if hint and r["agent"] == hint:
        score += 400
    if r["_cwd_rank"] == 2:
        score += 2000
    elif r["_cwd_rank"] == 1:
        score += 600
    elif target_cwd and r.get("cwd"):
        # Known different workspace: heavily penalize so another project's transcript cannot hijack this pane.
        score -= 2000

    cand_title = norm_title(r["title"])
    if target_title and len(target_title) >= 4 and cand_title and len(cand_title) >= 4:
        if target_title == cand_title:
            score += 350
        elif target_title in cand_title or cand_title in target_title:
            score += 220

    # Score live terminal screen fingerprint overlap on top 18 plausible candidates
    if fingerprints and idx < 18:
        tail_text = extract_tail_plain_text(r["path"])
        if tail_text:
            hits = 0
            for fp in fingerprints:
                if fp in tail_text:
                    hits += 1
            if hits > 0:
                score += hits * 200
    r["_score"] = score

results.sort(key=lambda r: (r["_score"], r["modified_ms"]), reverse=True)

clean_out = []
for r in results[:15]:
    r.pop("_cwd_rank", None)
    r.pop("_score", None)
    clean_out.append(r)

print(json.dumps(clean_out, ensure_ascii=False))
PYEOF
"##;

/// Incremental line-aligned JSONL reader using Python 3.
/// Args: `$1 = path`, `$2 = byte_offset`, `$3 = max_initial_bytes`, `$4 = max_chunk_bytes`.
const TAIL_TRANSCRIPT_SH: &str = r##"
PY="$(command -v python3 || command -v python)"
[ -n "$PY" ] || exit 127
"$PY" - "$1" "$2" "$3" "$4" <<'PYEOF'
import base64, json, os, sys

path = os.path.expanduser(sys.argv[1])
offset = int(sys.argv[2])
max_init = int(sys.argv[3])
max_chunk = int(sys.argv[4])

if not os.path.isfile(path):
    sys.exit(2)

size = os.path.getsize(path)
reset = False
if offset > size:
    offset = 0
    reset = True

if offset == 0 and size > max_init:
    offset = size - max_init
    reset = True
    align_next_nl = True
else:
    align_next_nl = False

if offset >= size:
    print(json.dumps({"file_bytes": size, "reset": reset, "data_b64": ""}))
    sys.exit(0)

to_read = min(size - offset, max_chunk)
with open(path, "rb") as fh:
    fh.seek(offset)
    data = fh.read(to_read)

if align_next_nl:
    nl = data.find(b"\n")
    if nl != -1:
        offset += nl + 1
        data = data[nl + 1:]

# Avoid returning a torn trailing line while the agent is mid-flush
last_nl = data.rfind(b"\n")
if last_nl != -1:
    usable = data[:last_nl + 1]
    new_offset = offset + last_nl + 1
else:
    # Single line without trailing newline: only accept if it parses as complete JSON
    try:
        json.loads(data.decode("utf-8"))
        usable = data
        new_offset = offset + len(data)
    except Exception:
        usable = b""
        new_offset = offset

print(json.dumps({
    "file_bytes": new_offset,
    "reset": reset,
    "data_b64": base64.b64encode(usable).decode("ascii"),
}))
PYEOF
"##;

// ============================================================================
// Pure-Rust Cross-Platform Local Discovery & Tailing (Windows / Linux / macOS)
// ============================================================================

fn looks_like_windows_path(p: &str) -> bool {
    let b = p.trim().as_bytes();
    (b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/'))
        || p.trim().starts_with(r"\\")
}

fn normalize_path_for_compare(raw: &str) -> String {
    let cleaned = crate::state::host::normalize_pwd_path(raw)
        .unwrap_or_else(|| raw.trim().to_string());
    let mut s = cleaned.trim().replace('\\', "/");
    // Strip Windows extended-length prefix \\?\ -> //?/
    if let Some(rest) = s.strip_prefix("//?/") {
        s = rest.to_string();
    }
    while s.len() > 1 && s.ends_with('/') {
        // Keep drive root "c:/" intact
        if s.len() == 3 && s.as_bytes()[1] == b':' {
            break;
        }
        s.pop();
    }
    if cfg!(windows) || looks_like_windows_path(&s) {
        s.to_ascii_lowercase()
    } else {
        s
    }
}

/// Expand a leading `~` or `~/` using an explicit home directory path if known.
fn expand_tilde_with_home(raw: &str, home: Option<&str>) -> String {
    let cleaned = crate::state::host::normalize_pwd_path(raw)
        .unwrap_or_else(|| raw.trim().to_string());
    let trimmed = cleaned.trim();
    if let Some(h) = home.map(str::trim).filter(|s| !s.is_empty()) {
        let h_trim = h.trim_end_matches(['/', '\\']);
        if trimmed == "~" {
            return h_trim.to_string();
        }
        if let Some(rest) = trimmed.strip_prefix("~/").or_else(|| trimmed.strip_prefix("~\\")) {
            return format!("{h_trim}/{rest}");
        }
    }
    trimmed.to_string()
}

/// Strip a standard OS home directory prefix (`/Users/<name>`, `/home/<name>`, `/var/home/<name>`,
/// `/root`, or `<drive>:/users/<name>`) from an already-normalized path so `~/proj/foo` can be
/// compared reliably against `/Users/alice/proj/foo` even when the remote `$HOME` is unknown.
fn strip_home_prefix_to_tilde(norm_path: &str) -> Option<String> {
    if norm_path == "~" || norm_path.starts_with("~/") {
        return Some(norm_path.to_string());
    }
    let parts: Vec<&str> = norm_path.split('/').filter(|s| !s.is_empty()).collect();
    if parts.len() >= 2 && (parts[0] == "Users" || parts[0] == "home") {
        let rest = &parts[2..];
        return Some(if rest.is_empty() {
            "~".to_string()
        } else {
            format!("~/{}", rest.join("/"))
        });
    }
    if parts.len() >= 3 && parts[0] == "var" && parts[1] == "home" {
        let rest = &parts[3..];
        return Some(if rest.is_empty() {
            "~".to_string()
        } else {
            format!("~/{}", rest.join("/"))
        });
    }
    if !parts.is_empty() && parts[0] == "root" {
        let rest = &parts[1..];
        return Some(if rest.is_empty() {
            "~".to_string()
        } else {
            format!("~/{}", rest.join("/"))
        });
    }
    if parts.len() >= 3
        && parts[0].len() == 2
        && parts[0].as_bytes()[1] == b':'
        && parts[1].eq_ignore_ascii_case("users")
    {
        let rest = &parts[3..];
        return Some(if rest.is_empty() {
            "~".to_string()
        } else {
            format!("~/{}", rest.join("/"))
        });
    }
    None
}

pub(crate) fn cwd_match_rank(cand_cwd: Option<&str>, target_cwd: &str) -> i32 {
    if target_cwd.trim().is_empty() {
        return 0;
    }
    let Some(c_raw) = cand_cwd.filter(|s| !s.trim().is_empty()) else {
        return 0;
    };
    let c = normalize_path_for_compare(c_raw);
    let t = normalize_path_for_compare(target_cwd);
    if c == t {
        return 2;
    }
    if c.starts_with(&format!("{t}/")) || t.starts_with(&format!("{c}/")) {
        return 1;
    }
    if t.starts_with("~/") || t == "~" || c.starts_with("~/") || c == "~" {
        if let (Some(ct), Some(tt)) = (
            strip_home_prefix_to_tilde(&c),
            strip_home_prefix_to_tilde(&t),
        ) {
            let (ct_cmp, tt_cmp) = if cfg!(windows)
                || looks_like_windows_path(c_raw)
                || looks_like_windows_path(target_cwd)
            {
                (ct.to_ascii_lowercase(), tt.to_ascii_lowercase())
            } else {
                (ct, tt)
            };
            if ct_cmp == tt_cmp {
                return 2;
            }
            if ct_cmp.starts_with(&format!("{tt_cmp}/"))
                || tt_cmp.starts_with(&format!("{ct_cmp}/"))
            {
                return 1;
            }
        }
    }
    0
}

/// Read raw JSONL lines from the tail of a local file without stripping JSON structure.
fn read_tail_raw_lines(path: &std::path::Path, max_bytes: usize) -> Vec<String> {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut f) = std::fs::File::open(path) else {
        return Vec::new();
    };
    let size = f.metadata().map(|m| m.len()).unwrap_or(0);
    let truncated = size > max_bytes as u64;
    if truncated {
        let _ = f.seek(SeekFrom::Start(size - max_bytes as u64));
    }
    let mut buf = vec![0u8; (size as usize).min(max_bytes)];
    let n = f.read(&mut buf).unwrap_or(0);
    buf.truncate(n);
    let mut slice: &[u8] = &buf;
    if truncated {
        if let Some(nl) = slice.iter().position(|&b| b == b'\n') {
            slice = &slice[nl + 1..];
        }
    }
    String::from_utf8_lossy(slice)
        .lines()
        .map(String::from)
        .collect()
}

fn mtime_ms(meta: &std::fs::Metadata) -> u64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn read_head_lines(path: &std::path::Path, max_bytes: usize) -> Vec<String> {
    use std::io::Read;
    let Ok(mut f) = std::fs::File::open(path) else {
        return Vec::new();
    };
    let mut buf = vec![0u8; max_bytes];
    let n = f.read(&mut buf).unwrap_or(0);
    buf.truncate(n);
    String::from_utf8_lossy(&buf)
        .lines()
        .map(String::from)
        .collect()
}

fn read_tail_decoded_text(path: &std::path::Path, max_bytes: usize) -> String {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut f) = std::fs::File::open(path) else {
        return String::new();
    };
    let size = f.metadata().map(|m| m.len()).unwrap_or(0);
    let start = size.saturating_sub(max_bytes as u64);
    let _ = f.seek(SeekFrom::Start(start));
    let mut buf = Vec::new();
    let _ = f.read_to_end(&mut buf);
    let raw = String::from_utf8_lossy(&buf);
    let mut pieces = Vec::new();
    for line in raw.lines() {
        let t = line.trim();
        if !t.starts_with('{') {
            continue;
        }
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(t) {
            collect_json_strings(&v, &mut pieces, 0);
        }
    }
    pieces.join("\n").to_ascii_lowercase()
}

fn collect_json_strings(v: &serde_json::Value, out: &mut Vec<String>, depth: usize) {
    if depth > 6 || out.len() > 2000 {
        return;
    }
    match v {
        serde_json::Value::String(s) => {
            if s.len() >= 4 {
                out.push(s.clone());
            }
        }
        serde_json::Value::Array(arr) => {
            for item in arr {
                collect_json_strings(item, out, depth + 1);
            }
        }
        serde_json::Value::Object(map) => {
            for val in map.values() {
                collect_json_strings(val, out, depth + 1);
            }
        }
        _ => {}
    }
}

fn first_line_clean(s: &str, max_chars: usize) -> String {
    let line = s
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("")
        .trim();
    line.chars().take(max_chars).collect()
}

/// Pure-Rust local session discovery across Windows, Linux, and macOS (zero shell / Python dependency).
pub(crate) fn discover_local_sessions_in_home(
    home: &std::path::Path,
    cwd: Option<&str>,
    agent_hint: AgentKind,
    pane_title: Option<&str>,
    screen_fingerprints: &[String],
) -> Vec<AgentSessionCandidate> {
    let home_str = home.to_string_lossy();
    let target_cwd_owned = expand_tilde_with_home(cwd.unwrap_or(""), Some(home_str.as_ref()));
    let target_cwd = target_cwd_owned.as_str();
    let title_low = pane_title.unwrap_or("").trim().to_ascii_lowercase();
    let fps_low: Vec<String> = screen_fingerprints
        .iter()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| s.chars().count() >= 6)
        .take(12)
        .collect();

    struct Scored {
        cand: AgentSessionCandidate,
        cwd_rank: i32,
        score: i64,
    }
    let mut found: Vec<Scored> = Vec::new();

    // 1. Claude Code: <home>/.claude/projects/*/*.jsonl
    let claude_root = home.join(".claude").join("projects");
    if let Ok(proj_dirs) = std::fs::read_dir(&claude_root) {
        let mut files: Vec<(u64, u64, std::path::PathBuf)> = Vec::new();
        for dir in proj_dirs.flatten() {
            if let Ok(entries) = std::fs::read_dir(dir.path()) {
                for ent in entries.flatten() {
                    let p = ent.path();
                    if p.extension().and_then(|e| e.to_str()) == Some("jsonl") {
                        if let Ok(meta) = ent.metadata() {
                            if meta.is_file() && meta.len() > 0 {
                                files.push((mtime_ms(&meta), meta.len(), p));
                            }
                        }
                    }
                }
            }
        }
        files.sort_by(|a, b| b.0.cmp(&a.0));
        for (mod_ms, bytes, p) in files.into_iter().take(40) {
            let mut cand_cwd: Option<String> = None;
            let mut title = String::new();
            for line in read_head_lines(&p, 65_536) {
                let Ok(v) = serde_json::from_str::<serde_json::Value>(line.trim()) else {
                    continue;
                };
                if cand_cwd.is_none() {
                    if let Some(c) = v.get("cwd").and_then(|x| x.as_str()).filter(|s| !s.is_empty()) {
                        cand_cwd = Some(c.to_string());
                    }
                }
                if v.get("type").and_then(|x| x.as_str()) == Some("ai-title") {
                    if let Some(t) = v.get("aiTitle").and_then(|x| x.as_str()).filter(|s| !s.trim().is_empty()) {
                        title = first_line_clean(t, 64);
                    }
                } else if title.is_empty() && v.get("type").and_then(|x| x.as_str()) == Some("user") {
                    if let Some(s) = v.pointer("/message/content").and_then(|x| x.as_str()) {
                        let clean = first_line_clean(s, 64);
                        if !clean.is_empty() && !clean.starts_with('<') {
                            title = clean;
                        }
                    }
                }
            }
            let id = p
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("claude")
                .to_string();
            let cwd_rank = cwd_match_rank(cand_cwd.as_deref(), target_cwd);
            found.push(Scored {
                cand: AgentSessionCandidate {
                    id,
                    agent: AgentKind::Claude,
                    path: p.to_string_lossy().into_owned(),
                    title: if title.is_empty() { "Claude Code".into() } else { title },
                    cwd: cand_cwd,
                    modified_ms: mod_ms,
                    file_bytes: bytes,
                    cwd_match: cwd_rank > 0,
                },
                cwd_rank,
                score: 0,
            });
        }
    }

    // 2. Codex: <home>/.codex/sessions/*/*/*/*.jsonl (recursive walk up to depth 4)
    let codex_root = home.join(".codex").join("sessions");
    if codex_root.is_dir() {
        let mut files: Vec<(u64, u64, std::path::PathBuf)> = Vec::new();
        let mut stack = vec![(codex_root, 0usize)];
        while let Some((dir, depth)) = stack.pop() {
            if depth > 4 {
                continue;
            }
            if let Ok(entries) = std::fs::read_dir(&dir) {
                for ent in entries.flatten() {
                    let p = ent.path();
                    if let Ok(meta) = ent.metadata() {
                        if meta.is_dir() {
                            stack.push((p, depth + 1));
                        } else if meta.is_file()
                            && meta.len() > 0
                            && p.extension().and_then(|e| e.to_str()) == Some("jsonl")
                        {
                            files.push((mtime_ms(&meta), meta.len(), p));
                        }
                    }
                }
            }
        }
        files.sort_by(|a, b| b.0.cmp(&a.0));
        for (mod_ms, bytes, p) in files.into_iter().take(40) {
            let mut cand_cwd: Option<String> = None;
            let mut title = String::new();
            let mut sid = p
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("codex")
                .to_string();
            for line in read_head_lines(&p, 65_536) {
                let Ok(v) = serde_json::from_str::<serde_json::Value>(line.trim()) else {
                    continue;
                };
                let rtype = v.get("type").and_then(|x| x.as_str()).unwrap_or("");
                if rtype == "session_meta" {
                    if let Some(c) = v.pointer("/payload/cwd").and_then(|x| x.as_str()).filter(|s| !s.is_empty()) {
                        cand_cwd = Some(c.to_string());
                    }
                    if let Some(id) = v.pointer("/payload/id").and_then(|x| x.as_str()).filter(|s| !s.is_empty()) {
                        sid = id.to_string();
                    }
                } else if rtype == "turn_context" && cand_cwd.is_none() {
                    if let Some(c) = v.pointer("/payload/cwd").and_then(|x| x.as_str()).filter(|s| !s.is_empty()) {
                        cand_cwd = Some(c.to_string());
                    }
                } else if rtype == "event_msg"
                    && title.is_empty()
                    && v.pointer("/payload/type").and_then(|x| x.as_str()) == Some("user_message")
                {
                    if let Some(m) = v
                        .pointer("/payload/message")
                        .or_else(|| v.pointer("/payload/text"))
                        .and_then(|x| x.as_str())
                    {
                        title = first_line_clean(m, 64);
                    }
                }
            }
            let cwd_rank = cwd_match_rank(cand_cwd.as_deref(), target_cwd);
            found.push(Scored {
                cand: AgentSessionCandidate {
                    id: sid,
                    agent: AgentKind::Codex,
                    path: p.to_string_lossy().into_owned(),
                    title: if title.is_empty() { "Codex".into() } else { title },
                    cwd: cand_cwd,
                    modified_ms: mod_ms,
                    file_bytes: bytes,
                    cwd_match: cwd_rank > 0,
                },
                cwd_rank,
                score: 0,
            });
        }
    }

    // 3. Antigravity CLI (`agy`): <home>/.gemini/antigravity-cli/brain/*/.system_generated/logs/transcript.jsonl
    let agy_cli_dir = home.join(".gemini").join("antigravity-cli");
    let mut agy_history_cwd: HashMap<String, String> = HashMap::new();
    let hist_path = agy_cli_dir.join("history.jsonl");
    if hist_path.is_file() {
        let hist_lines = read_tail_raw_lines(&hist_path, 512 * 1024);
        for line in hist_lines.iter().rev() {
            let Ok(v) = serde_json::from_str::<serde_json::Value>(line.trim()) else {
                continue;
            };
            if let (Some(cid), Some(ws)) = (
                v.get("conversationId").and_then(|x| x.as_str()),
                v.get("workspace").and_then(|x| x.as_str()),
            ) {
                if !cid.is_empty() && !ws.is_empty() {
                    agy_history_cwd
                        .entry(cid.to_string())
                        .or_insert_with(|| ws.to_string());
                }
            }
        }
    }
    let agy_root = agy_cli_dir.join("brain");
    if let Ok(conv_dirs) = std::fs::read_dir(&agy_root) {
        let mut files: Vec<(u64, u64, String, std::path::PathBuf)> = Vec::new();
        for ent in conv_dirs.flatten() {
            let conv_id = ent.file_name().to_string_lossy().into_owned();
            let p = ent
                .path()
                .join(".system_generated")
                .join("logs")
                .join("transcript.jsonl");
            if let Ok(meta) = std::fs::metadata(&p) {
                if meta.is_file() && meta.len() > 0 {
                    files.push((mtime_ms(&meta), meta.len(), conv_id, p));
                }
            }
        }
        files.sort_by(|a, b| b.0.cmp(&a.0));
        for (mod_ms, bytes, conv_id, p) in files.into_iter().take(60) {
            let mut title = String::new();
            let mut cand_cwd: Option<String> = agy_history_cwd.get(&conv_id).cloned();
            let head_lines = read_head_lines(&p, 65_536);
            // Skip internal subagent transcripts (their first line is SYSTEM_MESSAGE, not USER_INPUT)
            if let Some(first_line) = head_lines.first() {
                if let Ok(v0) = serde_json::from_str::<serde_json::Value>(first_line.trim()) {
                    if v0.get("type").and_then(|x| x.as_str()) == Some("SYSTEM_MESSAGE") {
                        continue;
                    }
                }
            }
            for line in &head_lines {
                let Ok(v) = serde_json::from_str::<serde_json::Value>(line.trim()) else {
                    continue;
                };
                if title.is_empty() && v.get("type").and_then(|x| x.as_str()) == Some("USER_INPUT") {
                    if let Some(raw) = v.get("content").and_then(|x| x.as_str()) {
                        let body = if let Some(start) = raw.find("<USER_REQUEST>") {
                            let after = &raw[start + "<USER_REQUEST>".len()..];
                            after.split("</USER_REQUEST>").next().unwrap_or(after)
                        } else {
                            raw
                        };
                        title = first_line_clean(body, 64);
                    }
                }
                if cand_cwd.is_none() {
                    if let Some(raw) = v.get("content").and_then(|x| x.as_str()) {
                        for marker in ["Command Working Directory:", "Active Workspaces:"] {
                            if let Some(pos) = raw.find(marker) {
                                let after = &raw[pos + marker.len()..];
                                for l in after.lines().take(3) {
                                    let t = l.trim().trim_start_matches('-').trim();
                                    if t.starts_with('/') || looks_like_windows_path(t) {
                                        cand_cwd = Some(t.to_string());
                                        break;
                                    }
                                }
                            }
                        }
                    }
                }
            }
            if cand_cwd.is_none() && !target_cwd.is_empty() {
                let norm_target = normalize_path_for_compare(target_cwd);
                let joined = head_lines.join("\n").replace("\\\\", "/").replace('\\', "/");
                let matched = if cfg!(windows) || looks_like_windows_path(target_cwd) {
                    joined.to_ascii_lowercase().contains(&norm_target)
                } else {
                    joined.contains(&norm_target)
                };
                if matched {
                    cand_cwd = Some(target_cwd.to_string());
                }
            }
            let cwd_rank = cwd_match_rank(cand_cwd.as_deref(), target_cwd);
            found.push(Scored {
                cand: AgentSessionCandidate {
                    id: conv_id,
                    agent: AgentKind::Agy,
                    path: p.to_string_lossy().into_owned(),
                    title: if title.is_empty() {
                        "Antigravity".into()
                    } else {
                        title
                    },
                    cwd: cand_cwd,
                    modified_ms: mod_ms,
                    file_bytes: bytes,
                    cwd_match: cwd_rank > 0,
                },
                cwd_rank,
                score: 0,
            });
        }
    }

    // Score & rank (agent hint + CWD + pane title + live VT screen fingerprints)
    for item in &mut found {
        let mut score = 0i64;
        if agent_hint != AgentKind::Unknown && item.cand.agent == agent_hint {
            score += 400;
        }
        score += match item.cwd_rank {
            2 => 2000,
            1 => 600,
            _ if !target_cwd.is_empty() && item.cand.cwd.is_some() => -2000,
            _ => 0,
        };
        if !title_low.is_empty() {
            let ct = item.cand.title.to_ascii_lowercase();
            if ct.len() >= 4 && (title_low.contains(&ct) || ct.contains(&title_low)) {
                score += 180;
            }
        }
        item.score = score;
    }

    // Only read JSONL tails for top candidates when fingerprints are available
    if !fps_low.is_empty() {
        found.sort_by(|a, b| (b.score, b.cand.modified_ms).cmp(&(a.score, a.cand.modified_ms)));
        for item in found.iter_mut().take(12) {
            let tail = read_tail_decoded_text(std::path::Path::new(&item.cand.path), 160 * 1024);
            if !tail.is_empty() {
                let hits = fps_low.iter().filter(|fp| tail.contains(fp.as_str())).count() as i64;
                item.score += hits * 200;
            }
        }
    }

    found.sort_by(|a, b| (b.score, b.cand.modified_ms).cmp(&(a.score, a.cand.modified_ms)));
    found.into_iter().take(15).map(|s| s.cand).collect()
}

/// Pure-Rust line-aligned incremental JSONL file reader for local Windows / Linux / macOS hosts.
pub(crate) fn tail_local_file(
    path: &str,
    mut offset: u64,
    max_init: usize,
    max_chunk: usize,
) -> Result<(u64, bool, String)> {
    use std::io::{Read, Seek, SeekFrom};
    let expanded = if let Some(rest) = path.strip_prefix("~/") {
        dirs::home_dir()
            .map(|h| h.join(rest))
            .unwrap_or_else(|| std::path::PathBuf::from(path))
    } else {
        std::path::PathBuf::from(path)
    };
    let mut file =
        std::fs::File::open(&expanded).with_context(|| format!("Failed to open {}", expanded.display()))?;
    let size = file.metadata()?.len();

    let mut reset = false;
    if offset > size {
        offset = 0;
        reset = true;
    }

    let align_next_nl = if offset == 0 && size > max_init as u64 {
        offset = size - max_init as u64;
        reset = true;
        true
    } else {
        false
    };

    if offset >= size {
        return Ok((size, reset, String::new()));
    }

    let to_read = ((size - offset) as usize).min(max_chunk);
    file.seek(SeekFrom::Start(offset))?;
    let mut data = vec![0u8; to_read];
    let n = file.read(&mut data)?;
    data.truncate(n);

    let mut slice: &[u8] = &data;
    if align_next_nl {
        if let Some(nl) = slice.iter().position(|&b| b == b'\n') {
            offset += (nl + 1) as u64;
            slice = &slice[nl + 1..];
        }
    }

    // Avoid returning a torn trailing line while the agent is mid-flush
    let (usable, new_offset) = if let Some(last_nl) = slice.iter().rposition(|&b| b == b'\n') {
        (&slice[..=last_nl], offset + (last_nl + 1) as u64)
    } else if serde_json::from_slice::<serde_json::Value>(slice).is_ok() {
        (slice, offset + slice.len() as u64)
    } else {
        (&[][..], offset)
    };

    Ok((
        new_offset,
        reset,
        String::from_utf8_lossy(usable).into_owned(),
    ))
}

// ============================================================================
// Remote Windows PowerShell Discovery & Tailing (SSH / herdr-core -> Windows)
// ============================================================================

fn ps_single_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

async fn discover_remote_windows_sessions(
    backend: &Arc<Backend>,
    host_id: &str,
    cwd: Option<&str>,
    agent_hint: AgentKind,
    pane_title: Option<&str>,
    screen_fingerprints: &[String],
) -> Result<Vec<AgentSessionCandidate>> {
    let cwd_ps = ps_single_quote(cwd.unwrap_or(""));
    let hint_ps = ps_single_quote(match agent_hint {
        AgentKind::Unknown => "",
        other => other.as_str(),
    });
    let title_ps = ps_single_quote(pane_title.unwrap_or(""));
    let fp_json = serde_json::to_string(screen_fingerprints).unwrap_or_else(|_| "[]".to_string());
    let fp_ps = ps_single_quote(&fp_json);

    let script = format!(
        r#"$OutputEncoding = [Console]::OutputEncoding = [System.Text.Encoding]::UTF8
$ErrorActionPreference = 'SilentlyContinue'
$targetCwd = ({cwd_ps}).Trim().Replace('\','/').TrimEnd('/').ToLowerInvariant()
$hint = ({hint_ps}).Trim().ToLowerInvariant()
$paneTitle = ({title_ps}).Trim().ToLowerInvariant()
$fps = @()
try {{ $fps = @(ConvertFrom-Json {fp_ps} | ForEach-Object {{ $_.ToString().Trim().ToLowerInvariant() }} | Where-Object {{ $_.Length -ge 6 }} | Select-Object -First 10) }} catch {{}}
$homeDir = $env:USERPROFILE
$epoch = [DateTime]::new(1970,1,1,0,0,0,[DateTimeKind]::Utc)
$items = New-Object System.Collections.Generic.List[object]

function NormPath([string]$p) {{
  if ([string]::IsNullOrWhiteSpace($p)) {{ return '' }}
  $s = $p.Trim()
  if ($s -match '^file://[^/]*/(.+)$') {{
    $s = [System.Uri]::UnescapeDataString($Matches[1])
  }}
  if ($s -eq '~') {{ $s = $homeDir }}
  elseif ($s.StartsWith('~/') -or $s.StartsWith('~\')) {{ $s = Join-Path $homeDir $s.Substring(2) }}
  return $s.Replace('\','/').TrimEnd('/').ToLowerInvariant()
}}
$targetCwd = NormPath ({cwd_ps})
function CwdRank([string]$c) {{
  if (-not $targetCwd -or -not $c) {{ return 0 }}
  $nc = NormPath $c
  if ($nc -eq $targetCwd) {{ return 2 }}
  if ($nc.StartsWith($targetCwd + '/') -or $targetCwd.StartsWith($nc + '/')) {{ return 1 }}
  return 0
}}

# 1. Claude Code
$claudeRoot = Join-Path $homeDir '.claude\projects'
if (Test-Path $claudeRoot) {{
  Get-ChildItem -Path $claudeRoot -Filter '*.jsonl' -Recurse -File | Sort-Object LastWriteTimeUtc -Descending | Select-Object -First 30 | ForEach-Object {{
    $cwdVal = $null; $titleVal = ''
    foreach ($l in (Get-Content -LiteralPath $_.FullName -TotalCount 40 -Encoding UTF8)) {{
      if (-not $l.TrimStart().StartsWith('{{')) {{ continue }}
      try {{ $o = ConvertFrom-Json $l }} catch {{ continue }}
      if (-not $cwdVal -and $o.cwd) {{ $cwdVal = [string]$o.cwd }}
      if ($o.type -eq 'ai-title' -and $o.aiTitle) {{ $titleVal = ([string]$o.aiTitle).Trim() }}
      elseif (-not $titleVal -and $o.type -eq 'user' -and $o.message.content -is [string]) {{
        $c = ($o.message.content -split "`n" | Where-Object {{ $_.Trim() }} | Select-Object -First 1)
        if ($c -and -not $c.TrimStart().StartsWith('<')) {{ $titleVal = $c.Trim() }}
      }}
    }}
    if ($titleVal.Length -gt 64) {{ $titleVal = $titleVal.Substring(0,64) }}
    $cr = CwdRank $cwdVal
    $items.Add([pscustomobject]@{{
      id = $_.BaseName; agent = 'claude'; path = $_.FullName;
      title = if ($titleVal) {{ $titleVal }} else {{ 'Claude Code' }};
      cwd = $cwdVal; modified_ms = [int64](($_.LastWriteTimeUtc - $epoch).TotalMilliseconds);
      file_bytes = [int64]$_.Length; cwd_match = ($cr -gt 0); _cwd_rank = $cr
    }})
  }}
}}

# 2. Codex
$codexRoot = Join-Path $homeDir '.codex\sessions'
if (Test-Path $codexRoot) {{
  Get-ChildItem -Path $codexRoot -Filter '*.jsonl' -Recurse -File | Sort-Object LastWriteTimeUtc -Descending | Select-Object -First 30 | ForEach-Object {{
    $cwdVal = $null; $titleVal = ''; $sid = $_.BaseName
    foreach ($l in (Get-Content -LiteralPath $_.FullName -TotalCount 40 -Encoding UTF8)) {{
      if (-not $l.TrimStart().StartsWith('{{')) {{ continue }}
      try {{ $o = ConvertFrom-Json $l }} catch {{ continue }}
      if ($o.type -eq 'session_meta') {{
        if ($o.payload.cwd) {{ $cwdVal = [string]$o.payload.cwd }}
        if ($o.payload.id) {{ $sid = [string]$o.payload.id }}
      }} elseif ($o.type -eq 'turn_context' -and -not $cwdVal -and $o.payload.cwd) {{
        $cwdVal = [string]$o.payload.cwd
      }} elseif ($o.type -eq 'event_msg' -and -not $titleVal -and $o.payload.type -eq 'user_message') {{
        $m = if ($o.payload.message) {{ [string]$o.payload.message }} else {{ [string]$o.payload.text }}
        if ($m) {{ $titleVal = ($m -split "`n" | Where-Object {{ $_.Trim() }} | Select-Object -First 1).Trim() }}
      }}
    }}
    if ($titleVal.Length -gt 64) {{ $titleVal = $titleVal.Substring(0,64) }}
    $cr = CwdRank $cwdVal
    $items.Add([pscustomobject]@{{
      id = $sid; agent = 'codex'; path = $_.FullName;
      title = if ($titleVal) {{ $titleVal }} else {{ 'Codex' }};
      cwd = $cwdVal; modified_ms = [int64](($_.LastWriteTimeUtc - $epoch).TotalMilliseconds);
      file_bytes = [int64]$_.Length; cwd_match = ($cr -gt 0); _cwd_rank = $cr
    }})
  }}
}}

# 3. Antigravity (agy)
$agyHistCwd = @{{}}
$agyHistFile = Join-Path $homeDir '.gemini\antigravity-cli\history.jsonl'
if (Test-Path $agyHistFile) {{
  foreach ($hl in (Get-Content -LiteralPath $agyHistFile -Tail 800 -Encoding UTF8)) {{
    if (-not $hl.TrimStart().StartsWith('{{')) {{ continue }}
    try {{ $ho = ConvertFrom-Json $hl }} catch {{ continue }}
    if ($ho.conversationId -and $ho.workspace) {{ $agyHistCwd[[string]$ho.conversationId] = [string]$ho.workspace }}
  }}
}}
$agyRoot = Join-Path $homeDir '.gemini\antigravity-cli\brain'
if (Test-Path $agyRoot) {{
  Get-ChildItem -Path $agyRoot -Directory | ForEach-Object {{
    $tp = Join-Path $_.FullName '.system_generated\logs\transcript.jsonl'
    if (Test-Path $tp) {{
      $fi = Get-Item -LiteralPath $tp
      $titleVal = ''; $cwdVal = $agyHistCwd[$_.Name]
      foreach ($l in (Get-Content -LiteralPath $tp -TotalCount 12 -Encoding UTF8)) {{
        if (-not $l.TrimStart().StartsWith('{{')) {{ continue }}
        try {{ $o = ConvertFrom-Json $l }} catch {{ continue }}
        if (-not $titleVal -and $o.type -eq 'USER_INPUT' -and $o.content) {{
          $raw = [string]$o.content
          if ($raw -match '(?s)<USER_REQUEST>(.*?)</USER_REQUEST>') {{ $raw = $Matches[1] }}
          $titleVal = ($raw -split "`n" | Where-Object {{ $_.Trim() }} | Select-Object -First 1).Trim()
        }}
        if (-not $cwdVal -and $o.content -and ([string]$o.content) -match 'Command Working Directory:\s*([^\r\n]+)') {{
          $cwdVal = $Matches[1].Trim()
        }}
      }}
      if ($titleVal.Length -gt 64) {{ $titleVal = $titleVal.Substring(0,64) }}
      $cr = CwdRank $cwdVal
      $items.Add([pscustomobject]@{{
        id = $_.Name; agent = 'agy'; path = $fi.FullName;
        title = if ($titleVal) {{ $titleVal }} else {{ 'Antigravity' }};
        cwd = $cwdVal; modified_ms = [int64](($fi.LastWriteTimeUtc - $epoch).TotalMilliseconds);
        file_bytes = [int64]$fi.Length; cwd_match = ($cr -gt 0); _cwd_rank = $cr
      }})
    }}
  }}
}}

$scored = foreach ($it in $items) {{
  $s = 0
  if ($hint -and $it.agent -eq $hint) {{ $s += 400 }}
  if ($it._cwd_rank -eq 2) {{ $s += 2000 }} elseif ($it._cwd_rank -eq 1) {{ $s += 600 }} elseif ($targetCwd -and $it.cwd) {{ $s -= 2000 }}
  if ($paneTitle -and $it.title) {{
    $tl = $it.title.ToLowerInvariant()
    if ($tl.Length -ge 4 -and ($paneTitle.Contains($tl) -or $tl.Contains($paneTitle))) {{ $s += 180 }}
  }}
  if ($fps.Count -gt 0) {{
    $tail = (Get-Content -LiteralPath $it.path -Tail 80 -Encoding UTF8) -join "`n"
    if ($tail) {{
      $tl2 = $tail.ToLowerInvariant()
      foreach ($fp in $fps) {{ if ($tl2.Contains($fp)) {{ $s += 200 }} }}
    }}
  }}
  [pscustomobject]@{{ score = $s; item = $it }}
}}

$out = @($scored | Sort-Object @{{Expression={{$_.score}};Descending=$true}}, @{{Expression={{$_.item.modified_ms}};Descending=$true}} | Select-Object -First 15 | ForEach-Object {{
  [pscustomobject]@{{
    id = $_.item.id; agent = $_.item.agent; path = $_.item.path; title = $_.item.title;
    cwd = $_.item.cwd; modified_ms = $_.item.modified_ms; file_bytes = $_.item.file_bytes; cwd_match = $_.item.cwd_match
  }}
}})
if ($out.Count -eq 0) {{ '[]' }} else {{ ConvertTo-Json -InputObject $out -Depth 4 -Compress }}
"#
    );

    let (code, stdout) = backend
        .exec_host_powershell(host_id, &script, 14, 512 * 1024)
        .await?;
    if code != 0 && stdout.is_empty() {
        return Err(anyhow!(
            "Remote Windows session discovery failed (exit {code})"
        ));
    }
    let text = String::from_utf8_lossy(&stdout);
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    let list: Vec<AgentSessionCandidate> =
        serde_json::from_str(trimmed).with_context(|| {
            let preview: String = trimmed.chars().take(200).collect();
            format!("Failed to parse Windows discovered sessions JSON: {preview}")
        })?;
    Ok(list)
}

async fn tail_remote_windows_file(
    backend: &Arc<Backend>,
    host_id: &str,
    session_path: &str,
    offset: u64,
    max_init: usize,
    max_chunk: usize,
) -> Result<(u64, bool, String)> {
    let path_ps = ps_single_quote(session_path);
    let script = format!(
        r#"$OutputEncoding = [Console]::OutputEncoding = [System.Text.Encoding]::UTF8
$ErrorActionPreference = 'Stop'
$path = {path_ps}
[int64]$offset = {offset}
[int64]$maxInit = {max_init}
[int64]$maxChunk = {max_chunk}
if (-not (Test-Path -LiteralPath $path -PathType Leaf)) {{ exit 2 }}
$fi = Get-Item -LiteralPath $path
[int64]$size = $fi.Length
$reset = $false
if ($offset -gt $size) {{ $offset = 0; $reset = $true }}
$alignNl = $false
if ($offset -eq 0 -and $size -gt $maxInit) {{ $offset = $size - $maxInit; $reset = $true; $alignNl = $true }}
if ($offset -ge $size) {{
  ConvertTo-Json @{{ file_bytes = $size; reset = $reset; data_b64 = '' }} -Compress
  exit 0
}}
[int]$toRead = [int][Math]::Min($size - $offset, $maxChunk)
$buf = New-Object byte[] $toRead
$fs = [System.IO.File]::Open($path, [System.IO.FileMode]::Open, [System.IO.FileAccess]::Read, [System.IO.FileShare]::ReadWrite)
try {{
  $null = $fs.Seek($offset, [System.IO.SeekOrigin]::Begin)
  $n = $fs.Read($buf, 0, $toRead)
}} finally {{ $fs.Dispose() }}
if ($n -lt $toRead) {{
  $trimmed = New-Object byte[] $n
  [Array]::Copy($buf, 0, $trimmed, 0, $n)
  $buf = $trimmed
}}
$startIdx = 0
if ($alignNl) {{
  $nl = [Array]::IndexOf($buf, [byte]10)
  if ($nl -ge 0) {{ $startIdx = $nl + 1; $offset += $nl + 1 }}
}}
$lastNl = [Array]::LastIndexOf($buf, [byte]10)
$usableLen = 0
if ($lastNl -ge $startIdx) {{
  $usableLen = $lastNl - $startIdx + 1
  $newOffset = $offset + $usableLen
}} else {{
  $newOffset = $offset
}}
$b64 = if ($usableLen -gt 0) {{ [Convert]::ToBase64String($buf, $startIdx, $usableLen) }} else {{ '' }}
ConvertTo-Json @{{ file_bytes = $newOffset; reset = $reset; data_b64 = $b64 }} -Compress
"#
    );

    let (code, stdout) = backend
        .exec_host_powershell(host_id, &script, 14, max_chunk * 2)
        .await?;
    if code != 0 {
        return Err(anyhow!(
            "Remote Windows transcript read failed (exit {code}) for {session_path}"
        ));
    }
    let resp: TailResponse = serde_json::from_slice(&stdout)
        .context("Failed to decode Windows transcript tail response")?;
    let chunk = if resp.data_b64.is_empty() {
        String::new()
    } else {
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(resp.data_b64.trim())
            .context("Failed to decode base64 Windows transcript chunk")?;
        String::from_utf8_lossy(&bytes).into_owned()
    };
    Ok((resp.file_bytes, resp.reset, chunk))
}

// ============================================================================
// Native Rex WebSocket Discovery & Tailing (`ws://` / `wss://` / Tailscale)
// ============================================================================

fn encode_claude_project_slug(cwd: &str) -> String {
    cwd.trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c
            } else {
                '-'
            }
        })
        .collect()
}

fn parse_iso_timestamp_ms(s: &str) -> Option<u64> {
    // Parse basic RFC3339 prefix `YYYY-MM-DDTHH:MM:SS` -> rough monotonic epoch ms for sorting
    let bytes = s.as_bytes();
    if bytes.len() < 19 {
        return None;
    }
    let y: u64 = s.get(0..4)?.parse().ok()?;
    let mo: u64 = s.get(5..7)?.parse().ok()?;
    let d: u64 = s.get(8..10)?.parse().ok()?;
    let h: u64 = s.get(11..13)?.parse().ok()?;
    let mi: u64 = s.get(14..16)?.parse().ok()?;
    let sec: u64 = s.get(17..19)?.parse().ok()?;
    let days = (y.saturating_sub(1970)) * 365 + mo * 30 + d;
    Some((((days * 24 + h) * 60 + mi) * 60 + sec) * 1000)
}

#[allow(clippy::too_many_arguments)]
async fn discover_rex_ws_sessions(
    fs: &crate::rex::fs::RexFsPool,
    host_id: &str,
    base_url: &str,
    session_id: &str,
    block_id: &str,
    cwd: Option<&str>,
    agent_hint: AgentKind,
    pane_title: Option<&str>,
    screen_fingerprints: &[String],
) -> Result<Vec<AgentSessionCandidate>> {
    use crate::rex::fs::join_rex_path;

    let mut target_cwd_owned = crate::state::host::normalize_pwd_path(cwd.unwrap_or(""))
        .unwrap_or_else(|| cwd.unwrap_or("").trim().to_string());
    let mut remote_home: Option<String> = None;
    let title_low = pane_title.unwrap_or("").trim().to_ascii_lowercase();
    let fps_low: Vec<String> = screen_fingerprints
        .iter()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| s.chars().count() >= 6)
        .take(10)
        .collect();

    struct Scored {
        cand: AgentSessionCandidate,
        cwd_rank: i32,
        score: i64,
        tail_lower: String,
    }
    let mut found: Vec<Scored> = Vec::new();

    let want_claude = matches!(agent_hint, AgentKind::Claude | AgentKind::Unknown);
    let want_codex = matches!(agent_hint, AgentKind::Codex | AgentKind::Unknown);
    let want_agy = matches!(agent_hint, AgentKind::Agy | AgentKind::Unknown);

    // 1. Claude Code: ~/.claude/projects/*/*.jsonl
    if want_claude {
        if let Ok(proj_res) = fs
            .list_dir(host_id, base_url, session_id, block_id, "~/.claude/projects", false, None)
            .await
        {
            if proj_res.status == "ok" {
                if remote_home.is_none() {
                    if let Some(h) = proj_res
                        .path
                        .strip_suffix("/.claude/projects")
                        .or_else(|| proj_res.path.strip_suffix("\\.claude\\projects"))
                    {
                        if !h.is_empty() {
                            remote_home = Some(h.to_string());
                            target_cwd_owned =
                                expand_tilde_with_home(&target_cwd_owned, remote_home.as_deref());
                        }
                    }
                }
                let target_cwd = target_cwd_owned.as_str();
                let target_slug = if target_cwd.is_empty() {
                    String::new()
                } else {
                    encode_claude_project_slug(target_cwd).to_ascii_lowercase()
                };
                let mut proj_dirs: Vec<String> = proj_res
                    .entries
                    .into_iter()
                    .filter(|e| !e.file && !e.name.starts_with('.'))
                    .map(|e| e.name)
                    .collect();
                proj_dirs.sort_by_key(|name| {
                    let nl = name.to_ascii_lowercase();
                    if !target_slug.is_empty() && nl == target_slug {
                        0
                    } else if !target_slug.is_empty() && (nl.contains(&target_slug) || target_slug.contains(&nl)) {
                        1
                    } else {
                        2
                    }
                });
                let base_proj = if proj_res.path.is_empty() {
                    "~/.claude/projects".to_string()
                } else {
                    proj_res.path
                };
                for dname in proj_dirs.into_iter().take(6) {
                    let pdir = join_rex_path(&base_proj, &dname);
                    if let Ok(files_res) = fs
                        .list_dir(host_id, base_url, session_id, block_id, &pdir, true, None)
                        .await
                    {
                        if files_res.status != "ok" {
                            continue;
                        }
                        let dir_abs = if files_res.path.is_empty() {
                            pdir
                        } else {
                            files_res.path
                        };
                        let jsonl_files: Vec<_> = files_res
                            .entries
                            .into_iter()
                            .filter(|e| e.file && e.name.ends_with(".jsonl"))
                            .take(10)
                            .collect();
                        for ent in jsonl_files {
                            let fpath = join_rex_path(&dir_abs, &ent.name);
                            let Ok((size, truncated, tail_bytes)) = fs
                                .download_file(
                                    host_id,
                                    base_url,
                                    session_id,
                                    block_id,
                                    &fpath,
                                    96 * 1024,
                                    true,
                                    None,
                                )
                                .await
                            else {
                                continue;
                            };
                            if size == 0 {
                                continue;
                            }
                            let text = String::from_utf8_lossy(&tail_bytes);
                            let mut cand_cwd: Option<String> = None;
                            let mut title = String::new();
                            let mut mod_ms = 0u64;
                            let mut decoded_parts = Vec::new();
                            for line in text.lines() {
                                let Ok(v) = serde_json::from_str::<serde_json::Value>(line.trim()) else {
                                    continue;
                                };
                                if let Some(ts) = v.get("timestamp").and_then(|x| x.as_str()).and_then(parse_iso_timestamp_ms) {
                                    mod_ms = mod_ms.max(ts);
                                }
                                if cand_cwd.is_none() {
                                    if let Some(c) = v.get("cwd").and_then(|x| x.as_str()).filter(|s| !s.is_empty()) {
                                        cand_cwd = Some(c.to_string());
                                    }
                                }
                                if v.get("type").and_then(|x| x.as_str()) == Some("ai-title") {
                                    if let Some(t) = v.get("aiTitle").and_then(|x| x.as_str()).filter(|s| !s.trim().is_empty()) {
                                        title = first_line_clean(t, 64);
                                    }
                                } else if title.is_empty() && v.get("type").and_then(|x| x.as_str()) == Some("user") {
                                    if let Some(s) = v.pointer("/message/content").and_then(|x| x.as_str()) {
                                        let clean = first_line_clean(s, 64);
                                        if !clean.is_empty() && !clean.starts_with('<') {
                                            title = clean;
                                        }
                                    }
                                }
                                if !fps_low.is_empty() {
                                    collect_json_strings(&v, &mut decoded_parts, 0);
                                }
                            }
                            if truncated && (cand_cwd.is_none() || title.is_empty()) {
                                if let Ok((_, _, head_bytes)) = fs
                                    .download_file(
                                        host_id,
                                        base_url,
                                        session_id,
                                        block_id,
                                        &fpath,
                                        24 * 1024,
                                        false,
                                        None,
                                    )
                                    .await
                                {
                                    for line in String::from_utf8_lossy(&head_bytes).lines() {
                                        let Ok(v) = serde_json::from_str::<serde_json::Value>(line.trim()) else {
                                            continue;
                                        };
                                        if cand_cwd.is_none() {
                                            if let Some(c) = v.get("cwd").and_then(|x| x.as_str()).filter(|s| !s.is_empty()) {
                                                cand_cwd = Some(c.to_string());
                                            }
                                        }
                                        if title.is_empty() && v.get("type").and_then(|x| x.as_str()) == Some("user") {
                                            if let Some(s) = v.pointer("/message/content").and_then(|x| x.as_str()) {
                                                let clean = first_line_clean(s, 64);
                                                if !clean.is_empty() && !clean.starts_with('<') {
                                                    title = clean;
                                                }
                                            }
                                        }
                                        if cand_cwd.is_some() && !title.is_empty() {
                                            break;
                                        }
                                    }
                                }
                            }
                            let id = ent.name.trim_end_matches(".jsonl").to_string();
                            if cand_cwd.is_none() && !target_cwd.is_empty() {
                        let norm_target = normalize_path_for_compare(target_cwd);
                        let norm_tail = text.replace("\\\\", "/").replace('\\', "/");
                        let matched = if cfg!(windows) || looks_like_windows_path(target_cwd) {
                            norm_tail.to_ascii_lowercase().contains(&norm_target)
                        } else {
                            norm_tail.contains(&norm_target)
                        };
                        if matched {
                            cand_cwd = Some(target_cwd.to_string());
                        }
                    }
                    let cwd_rank = cwd_match_rank(cand_cwd.as_deref(), target_cwd);
                            found.push(Scored {
                                cand: AgentSessionCandidate {
                                    id,
                                    agent: AgentKind::Claude,
                                    path: fpath,
                                    title: if title.is_empty() { "Claude Code".into() } else { title },
                                    cwd: cand_cwd,
                                    modified_ms: mod_ms,
                                    file_bytes: size,
                                    cwd_match: cwd_rank > 0,
                                },
                                cwd_rank,
                                score: 0,
                                tail_lower: decoded_parts.join("\n").to_ascii_lowercase(),
                            });
                        }
                    }
                }
            }
        }
    }

    // 2. Codex: ~/.codex/sessions/YYYY/MM/DD/rollout-*.jsonl
    if want_codex {
        if let Ok(years_res) = fs
            .list_dir(host_id, base_url, session_id, block_id, "~/.codex/sessions", false, None)
            .await
        {
            if years_res.status == "ok" {
                if remote_home.is_none() {
                    if let Some(h) = years_res
                        .path
                        .strip_suffix("/.codex/sessions")
                        .or_else(|| years_res.path.strip_suffix("\\.codex\\sessions"))
                    {
                        if !h.is_empty() {
                            remote_home = Some(h.to_string());
                            target_cwd_owned =
                                expand_tilde_with_home(&target_cwd_owned, remote_home.as_deref());
                        }
                    }
                }
                let target_cwd = target_cwd_owned.as_str();
                let base_codex = if years_res.path.is_empty() {
                    "~/.codex/sessions".to_string()
                } else {
                    years_res.path
                };
                let mut years: Vec<String> = years_res
                    .entries
                    .into_iter()
                    .filter(|e| !e.file)
                    .map(|e| e.name)
                    .collect();
                years.sort();
                years.reverse();
                let mut codex_files: Vec<String> = Vec::new();
                'codex_walk: for y in years.into_iter().take(2) {
                    let yp = join_rex_path(&base_codex, &y);
                    let Ok(mres) = fs.list_dir(host_id, base_url, session_id, block_id, &yp, false, None).await else {
                        continue;
                    };
                    let mut months: Vec<String> = mres.entries.into_iter().filter(|e| !e.file).map(|e| e.name).collect();
                    months.sort();
                    months.reverse();
                    for m in months.into_iter().take(2) {
                        let mp = join_rex_path(&yp, &m);
                        let Ok(dres) = fs.list_dir(host_id, base_url, session_id, block_id, &mp, false, None).await else {
                            continue;
                        };
                        let mut days: Vec<String> = dres.entries.into_iter().filter(|e| !e.file).map(|e| e.name).collect();
                        days.sort();
                        days.reverse();
                        for d in days.into_iter().take(4) {
                            let dp = join_rex_path(&mp, &d);
                            let Ok(fres) = fs.list_dir(host_id, base_url, session_id, block_id, &dp, true, None).await else {
                                continue;
                            };
                            let mut files: Vec<String> = fres
                                .entries
                                .into_iter()
                                .filter(|e| e.file && e.name.ends_with(".jsonl"))
                                .map(|e| e.name)
                                .collect();
                            files.sort();
                            files.reverse();
                            for f in files {
                                codex_files.push(join_rex_path(&dp, &f));
                                if codex_files.len() >= 12 {
                                    break 'codex_walk;
                                }
                            }
                        }
                    }
                }
                for fpath in codex_files {
                    let Ok((size, truncated, head_bytes)) = fs
                        .download_file(host_id, base_url, session_id, block_id, &fpath, 64 * 1024, false, None)
                        .await
                    else {
                        continue;
                    };
                    if size == 0 {
                        continue;
                    }
                    let text = String::from_utf8_lossy(&head_bytes);
                    let mut cand_cwd: Option<String> = None;
                    let mut title = String::new();
                    let mut sid = fpath
                        .rsplit(['/', '\\'])
                        .next()
                        .unwrap_or("codex")
                        .trim_end_matches(".jsonl")
                        .to_string();
                    let mut mod_ms = 0u64;
                    let mut decoded_parts = Vec::new();
                    for line in text.lines() {
                        let Ok(v) = serde_json::from_str::<serde_json::Value>(line.trim()) else {
                            continue;
                        };
                        if let Some(ts) = v.get("timestamp").and_then(|x| x.as_str()).and_then(parse_iso_timestamp_ms) {
                            mod_ms = mod_ms.max(ts);
                        }
                        let rtype = v.get("type").and_then(|x| x.as_str()).unwrap_or("");
                        if rtype == "session_meta" {
                            if let Some(c) = v.pointer("/payload/cwd").and_then(|x| x.as_str()).filter(|s| !s.is_empty()) {
                                cand_cwd = Some(c.to_string());
                            }
                            if let Some(id) = v.pointer("/payload/id").and_then(|x| x.as_str()).filter(|s| !s.is_empty()) {
                                sid = id.to_string();
                            }
                        } else if rtype == "turn_context" && cand_cwd.is_none() {
                            if let Some(c) = v.pointer("/payload/cwd").and_then(|x| x.as_str()).filter(|s| !s.is_empty()) {
                                cand_cwd = Some(c.to_string());
                            }
                        } else if rtype == "event_msg"
                            && title.is_empty()
                            && v.pointer("/payload/type").and_then(|x| x.as_str()) == Some("user_message")
                        {
                            if let Some(m) = v
                                .pointer("/payload/message")
                                .or_else(|| v.pointer("/payload/text"))
                                .and_then(|x| x.as_str())
                            {
                                title = first_line_clean(m, 64);
                            }
                        }
                        if !fps_low.is_empty() && !truncated {
                            collect_json_strings(&v, &mut decoded_parts, 0);
                        }
                    }
                    if cand_cwd.is_none() && !target_cwd.is_empty() {
                        let norm_target = normalize_path_for_compare(target_cwd);
                        let norm_tail = text.replace("\\\\", "/").replace('\\', "/");
                        let matched = if cfg!(windows) || looks_like_windows_path(target_cwd) {
                            norm_tail.to_ascii_lowercase().contains(&norm_target)
                        } else {
                            norm_tail.contains(&norm_target)
                        };
                        if matched {
                            cand_cwd = Some(target_cwd.to_string());
                        }
                    }
                    let cwd_rank = cwd_match_rank(cand_cwd.as_deref(), target_cwd);
                    if truncated && (!fps_low.is_empty() || cwd_rank > 0) {
                        if let Ok((_, _, tail_bytes)) = fs
                            .download_file(host_id, base_url, session_id, block_id, &fpath, 48 * 1024, true, None)
                            .await
                        {
                            for line in String::from_utf8_lossy(&tail_bytes).lines() {
                                let Ok(v) = serde_json::from_str::<serde_json::Value>(line.trim()) else {
                                    continue;
                                };
                                if let Some(ts) = v.get("timestamp").and_then(|x| x.as_str()).and_then(parse_iso_timestamp_ms) {
                                    mod_ms = mod_ms.max(ts);
                                }
                                if !fps_low.is_empty() {
                                    collect_json_strings(&v, &mut decoded_parts, 0);
                                }
                            }
                        }
                    }
                    found.push(Scored {
                        cand: AgentSessionCandidate {
                            id: sid,
                            agent: AgentKind::Codex,
                            path: fpath,
                            title: if title.is_empty() { "Codex".into() } else { title },
                            cwd: cand_cwd,
                            modified_ms: mod_ms,
                            file_bytes: size,
                            cwd_match: cwd_rank > 0,
                        },
                        cwd_rank,
                        score: 0,
                        tail_lower: decoded_parts.join("\n").to_ascii_lowercase(),
                    });
                }
            }
        }
    }

    // 3. Antigravity CLI (`agy`): read ~/.gemini/antigravity-cli/history.jsonl tail FIRST so we
    //    always discover the newest real user conversations (never truncated by alphabetical UUID
    //    listing of `brain/`, and never polluted by internal subagent transcripts).
    if want_agy {
        let mut base_brain = "~/.gemini/antigravity-cli/brain".to_string();
        let mut brain_dir_entries: Vec<String> = Vec::new();
        if let Ok(brain_res) = fs
            .list_dir(
                host_id,
                base_url,
                session_id,
                block_id,
                "~/.gemini/antigravity-cli/brain",
                false,
                None,
            )
            .await
        {
            if brain_res.status == "ok" {
                if !brain_res.path.is_empty() {
                    if remote_home.is_none() {
                        if let Some(h) = brain_res
                            .path
                            .strip_suffix("/.gemini/antigravity-cli/brain")
                            .or_else(|| {
                                brain_res.path.strip_suffix("\\.gemini\\antigravity-cli\\brain")
                            })
                        {
                            if !h.is_empty() {
                                remote_home = Some(h.to_string());
                                target_cwd_owned = expand_tilde_with_home(
                                    &target_cwd_owned,
                                    remote_home.as_deref(),
                                );
                            }
                        }
                    }
                    base_brain = brain_res.path;
                }
                brain_dir_entries = brain_res
                    .entries
                    .into_iter()
                    .filter(|e| !e.file && !e.name.starts_with('.'))
                    .map(|e| e.name)
                    .collect();
            }
        }
        let target_cwd = target_cwd_owned.as_str();

        let mut all_hist_cids: Vec<(String, Option<String>, u64, i32)> = Vec::new();
        let mut seen_cids: std::collections::HashSet<String> = std::collections::HashSet::new();

        if let Ok((_, _, hist_bytes)) = fs
            .download_file(
                host_id,
                base_url,
                session_id,
                block_id,
                "~/.gemini/antigravity-cli/history.jsonl",
                512 * 1024,
                true,
                None,
            )
            .await
        {
            for line in String::from_utf8_lossy(&hist_bytes).lines().rev() {
                let Ok(v) = serde_json::from_str::<serde_json::Value>(line.trim()) else {
                    continue;
                };
                let Some(cid) = v
                    .get("conversationId")
                    .and_then(|x| x.as_str())
                    .filter(|s| !s.is_empty())
                else {
                    continue;
                };
                if seen_cids.insert(cid.to_string()) {
                    let ws = v
                        .get("workspace")
                        .and_then(|x| x.as_str())
                        .filter(|s| !s.is_empty())
                        .map(String::from);
                    let ts = v.get("timestamp").and_then(|x| x.as_u64()).unwrap_or(0);
                    let rank = cwd_match_rank(ws.as_deref(), target_cwd);
                    all_hist_cids.push((cid.to_string(), ws, ts, rank));
                }
            }
        }
        // Prioritize workspace-matching conversations BEFORE truncating so older active panes
        // (e.g. clipboardSync) are never evicted by newer conversations from other workspaces.
        all_hist_cids.sort_by(|a, b| (b.3, b.2).cmp(&(a.3, a.2)));
        let mut ordered_cids: Vec<(String, Option<String>, u64)> = all_hist_cids
            .into_iter()
            .take(25)
            .map(|(cid, ws, ts, _)| (cid, ws, ts))
            .collect();

        if ordered_cids.len() < 12 {
            for name in brain_dir_entries {
                if seen_cids.insert(name.clone()) {
                    ordered_cids.push((name, None, 0));
                    if ordered_cids.len() >= 20 {
                        break;
                    }
                }
            }
        }

        for (cid, hist_ws, hist_ts) in ordered_cids {
            let conv_dir = join_rex_path(&base_brain, &cid);
            let sys_dir = join_rex_path(&conv_dir, ".system_generated");
            let logs_dir = join_rex_path(&sys_dir, "logs");
            let tpath = join_rex_path(&logs_dir, "transcript.jsonl");
            let Ok((size, truncated, tail_bytes)) = fs
                .download_file(
                    host_id,
                    base_url,
                    session_id,
                    block_id,
                    &tpath,
                    96 * 1024,
                    true,
                    None,
                )
                .await
            else {
                continue;
            };
            if size == 0 {
                continue;
            }
            let text = String::from_utf8_lossy(&tail_bytes);
            if !truncated {
                if let Some(first_line) = text.lines().find(|l| !l.trim().is_empty()) {
                    if let Ok(v0) = serde_json::from_str::<serde_json::Value>(first_line.trim()) {
                        if v0.get("type").and_then(|x| x.as_str()) == Some("SYSTEM_MESSAGE") {
                            continue;
                        }
                    }
                }
            }
            let mut title = String::new();
            let mut cand_cwd: Option<String> = hist_ws;
            let mut mod_ms = hist_ts;
            let mut decoded_parts = Vec::new();
            for line in text.lines() {
                let Ok(v) = serde_json::from_str::<serde_json::Value>(line.trim()) else {
                    continue;
                };
                if let Some(ts) = v.get("created_at").and_then(|x| x.as_str()).and_then(parse_iso_timestamp_ms) {
                    mod_ms = mod_ms.max(ts);
                }
                if title.is_empty() && v.get("type").and_then(|x| x.as_str()) == Some("USER_INPUT") {
                    if let Some(raw) = v.get("content").and_then(|x| x.as_str()) {
                        let body = if let Some(start) = raw.find("<USER_REQUEST>") {
                            let after = &raw[start + "<USER_REQUEST>".len()..];
                            after.split("</USER_REQUEST>").next().unwrap_or(after)
                        } else {
                            raw
                        };
                        title = first_line_clean(body, 64);
                    }
                }
                if cand_cwd.is_none() {
                    if let Some(raw) = v.get("content").and_then(|x| x.as_str()) {
                        for marker in ["Command Working Directory:", "Active Workspaces:"] {
                            if let Some(pos) = raw.find(marker) {
                                let after = &raw[pos + marker.len()..];
                                for l in after.lines().take(3) {
                                    let t = l.trim().trim_start_matches('-').trim();
                                    if t.starts_with('/') || looks_like_windows_path(t) {
                                        cand_cwd = Some(t.to_string());
                                        break;
                                    }
                                }
                            }
                        }
                    }
                }
                if !fps_low.is_empty() {
                    collect_json_strings(&v, &mut decoded_parts, 0);
                }
            }
            if truncated && (cand_cwd.is_none() || title.is_empty()) {
                if let Ok((_, _, head_bytes)) = fs
                    .download_file(
                        host_id,
                        base_url,
                        session_id,
                        block_id,
                        &tpath,
                        24 * 1024,
                        false,
                        None,
                    )
                    .await
                {
                    let head_text = String::from_utf8_lossy(&head_bytes);
                    if let Some(first_line) = head_text.lines().find(|l| !l.trim().is_empty()) {
                        if let Ok(v0) = serde_json::from_str::<serde_json::Value>(first_line.trim()) {
                            if v0.get("type").and_then(|x| x.as_str()) == Some("SYSTEM_MESSAGE") {
                                continue;
                            }
                        }
                    }
                    for line in head_text.lines() {
                        let Ok(v) = serde_json::from_str::<serde_json::Value>(line.trim()) else {
                            continue;
                        };
                        if title.is_empty() && v.get("type").and_then(|x| x.as_str()) == Some("USER_INPUT") {
                            if let Some(raw) = v.get("content").and_then(|x| x.as_str()) {
                                let body = if let Some(start) = raw.find("<USER_REQUEST>") {
                                    let after = &raw[start + "<USER_REQUEST>".len()..];
                                    after.split("</USER_REQUEST>").next().unwrap_or(after)
                                } else {
                                    raw
                                };
                                title = first_line_clean(body, 64);
                            }
                        }
                        if cand_cwd.is_none() {
                            if let Some(raw) = v.get("content").and_then(|x| x.as_str()) {
                                for marker in ["Command Working Directory:", "Active Workspaces:"] {
                                    if let Some(pos) = raw.find(marker) {
                                        let after = &raw[pos + marker.len()..];
                                        for l in after.lines().take(3) {
                                            let t = l.trim().trim_start_matches('-').trim();
                                            if t.starts_with('/') || looks_like_windows_path(t) {
                                                cand_cwd = Some(t.to_string());
                                                break;
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        if cand_cwd.is_some() && !title.is_empty() {
                            break;
                        }
                    }
                }
            }
            if cand_cwd.is_none() && !target_cwd.is_empty() {
                let norm_target = normalize_path_for_compare(target_cwd);
                let norm_tail = text.replace("\\\\", "/").replace('\\', "/");
                let matched = if cfg!(windows) || looks_like_windows_path(target_cwd) {
                    norm_tail.to_ascii_lowercase().contains(&norm_target)
                } else {
                    norm_tail.contains(&norm_target)
                };
                if matched {
                    cand_cwd = Some(target_cwd.to_string());
                }
            }
            let cwd_rank = cwd_match_rank(cand_cwd.as_deref(), target_cwd);
            found.push(Scored {
                cand: AgentSessionCandidate {
                    id: cid,
                    agent: AgentKind::Agy,
                    path: tpath,
                    title: if title.is_empty() { "Antigravity".into() } else { title },
                    cwd: cand_cwd,
                    modified_ms: mod_ms,
                    file_bytes: size,
                    cwd_match: cwd_rank > 0,
                },
                cwd_rank,
                score: 0,
                tail_lower: decoded_parts.join("\n").to_ascii_lowercase(),
            });
        }
    }

    let target_cwd = target_cwd_owned.as_str();
    for item in &mut found {
        let mut score = 0i64;
        if agent_hint != AgentKind::Unknown && item.cand.agent == agent_hint {
            score += 400;
        }
        score += match item.cwd_rank {
            2 => 2000,
            1 => 600,
            _ if !target_cwd.is_empty() && item.cand.cwd.is_some() => -2000,
            _ => 0,
        };
        if !title_low.is_empty() {
            let ct = item.cand.title.to_ascii_lowercase();
            if ct.len() >= 4 && (title_low.contains(&ct) || ct.contains(&title_low)) {
                score += 180;
            }
        }
        if !fps_low.is_empty() && !item.tail_lower.is_empty() {
            let hits = fps_low
                .iter()
                .filter(|fp| item.tail_lower.contains(fp.as_str()))
                .count() as i64;
            score += hits * 200;
        }
        item.score = score;
    }

    found.sort_by(|a, b| (b.score, b.cand.modified_ms).cmp(&(a.score, a.cand.modified_ms)));
    Ok(found.into_iter().take(15).map(|s| s.cand).collect())
}

#[allow(clippy::too_many_arguments)]
async fn tail_rex_ws_file(
    fs: &crate::rex::fs::RexFsPool,
    host_id: &str,
    base_url: &str,
    session_id: &str,
    block_id: &str,
    session_path: &str,
    prev_offset: u64,
    max_init: usize,
) -> Result<(u64, bool, String)> {
    let skip_eq = (prev_offset > 0).then_some(prev_offset);
    let (total_bytes, truncated, buf) = fs
        .download_file(
            host_id,
            base_url,
            session_id,
            block_id,
            session_path,
            max_init,
            true,
            skip_eq,
        )
        .await?;

    if buf.is_empty() && total_bytes == prev_offset {
        return Ok((total_bytes, false, String::new()));
    }

    let mut slice: &[u8] = &buf;
    if truncated {
        if let Some(nl) = slice.iter().position(|&b| b == b'\n') {
            slice = &slice[nl + 1..];
        }
    }
    let usable = if let Some(last_nl) = slice.iter().rposition(|&b| b == b'\n') {
        &slice[..=last_nl]
    } else if serde_json::from_slice::<serde_json::Value>(slice).is_ok() {
        slice
    } else {
        &[]
    };

    // Because Rex `download_begin` streams the file (keeping last `max_init`), always return
    // `reset = true` so `fetch_transcript_snapshot` cleanly replaces the buffer without duplication.
    Ok((
        total_bytes,
        true,
        String::from_utf8_lossy(usable).into_owned(),
    ))
}

// =============================================================================
// Workspace File Discovery for `@` File-Reference Autocomplete
// =============================================================================

const WORKSPACE_FILES_TTL_SECS: u64 = 25;
const WORKSPACE_FILES_MAX_COUNT: usize = 2000;

static WORKSPACE_FILES_CACHE: std::sync::OnceLock<
    Mutex<HashMap<(String, String), (std::time::Instant, Vec<String>)>>,
> = std::sync::OnceLock::new();

fn workspace_files_cache(
) -> &'static Mutex<HashMap<(String, String), (std::time::Instant, Vec<String>)>> {
    WORKSPACE_FILES_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn should_skip_workspace_dir(name: &str) -> bool {
    matches!(
        name,
        ".git"
            | "node_modules"
            | "target"
            | "build"
            | ".build"
            | "dist"
            | ".gradle"
            | "__pycache__"
            | ".venv"
            | "venv"
            | ".next"
            | ".nuxt"
            | "DerivedData"
            | "Pods"
            | ".idea"
            | ".cache"
            | ".cargo"
            | ".turbo"
    )
}

/// List relative workspace files inside `cwd` on `host_id` for `@` mention autocomplete.
/// Cached in-memory for 25 seconds per `(host_id, cwd)` and works across Local, Rex WebSocket,
/// remote Windows, and remote POSIX (SSH / `herdr-core`) hosts.
pub async fn list_workspace_files(
    backend: &Arc<Backend>,
    host_id: &str,
    cwd: Option<&str>,
) -> Result<Vec<String>> {
    let norm_cwd = cwd
        .and_then(crate::state::host::normalize_pwd_path)
        .unwrap_or_else(|| ".".to_string());
    let cache_key = (host_id.to_string(), norm_cwd.clone());
    if let Ok(guard) = workspace_files_cache().lock() {
        if let Some((at, list)) = guard.get(&cache_key) {
            if !list.is_empty() && at.elapsed().as_secs() < WORKSPACE_FILES_TTL_SECS {
                return Ok(list.clone());
            }
        }
    }

    let files = list_workspace_files_uncached(backend, host_id, &norm_cwd).await?;
    if !files.is_empty() {
        if let Ok(mut guard) = workspace_files_cache().lock() {
            if guard.len() > 64 {
                guard.clear();
            }
            guard.insert(cache_key, (std::time::Instant::now(), files.clone()));
        }
    }
    Ok(files)
}

async fn list_workspace_files_uncached(
    backend: &Arc<Backend>,
    host_id: &str,
    cwd: &str,
) -> Result<Vec<String>> {
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    if backend.is_local_host(host_id) {
        let cwd_owned = cwd.to_string();
        return tokio::task::spawn_blocking(move || Ok(list_local_workspace_files(&cwd_owned)))
            .await
            .map_err(|e| anyhow!("Local workspace file scan failed: {e}"))?;
    }

    if let Some((base_url, sid, bid, true)) = backend.rex_fs_anchor(host_id) {
        return list_rex_ws_workspace_files(&backend.rex_fs, host_id, &base_url, &sid, &bid, cwd)
            .await;
    }

    let is_windows_remote = backend.host_remote_os(host_id) == crate::shells::RemoteOs::Windows
        || looks_like_windows_path(cwd);
    if is_windows_remote {
        if let Ok(list) = list_remote_windows_workspace_files(backend, host_id, cwd).await {
            return Ok(list);
        }
    } else if let Ok(list) = list_remote_posix_workspace_files(backend, host_id, cwd).await {
        return Ok(list);
    }

    if let Some((base_url, sid, bid, _)) = backend.rex_fs_anchor(host_id) {
        return list_rex_ws_workspace_files(&backend.rex_fs, host_id, &base_url, &sid, &bid, cwd)
            .await;
    }

    Ok(Vec::new())
}

#[cfg(not(any(target_os = "ios", target_os = "android")))]
fn list_local_workspace_files(cwd: &str) -> Vec<String> {
    use std::path::PathBuf;
    let cleaned = crate::state::host::normalize_pwd_path(cwd).unwrap_or_else(|| cwd.to_string());
    let root = if cleaned == "~" {
        dirs::home_dir().unwrap_or_else(|| PathBuf::from("."))
    } else if let Some(rest) = cleaned.strip_prefix("~/") {
        dirs::home_dir()
            .map(|h| h.join(rest))
            .unwrap_or_else(|| PathBuf::from(&cleaned))
    } else {
        PathBuf::from(&cleaned)
    };
    if !root.is_dir() {
        return Vec::new();
    }
    let mut out: Vec<String> = Vec::new();
    let mut queue: std::collections::VecDeque<(PathBuf, String, usize)> =
        std::collections::VecDeque::new();
    queue.push_back((root, String::new(), 0));

    while let Some((dir, rel_prefix, depth)) = queue.pop_front() {
        if out.len() >= WORKSPACE_FILES_MAX_COUNT || depth > 6 {
            break;
        }
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut children: Vec<(String, PathBuf, bool)> = Vec::new();
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.is_empty() || name == ".DS_Store" {
                continue;
            }
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_symlink() {
                continue;
            }
            let is_dir = ft.is_dir();
            if is_dir && should_skip_workspace_dir(&name) {
                continue;
            }
            children.push((name, entry.path(), is_dir));
        }
        children.sort_by(|a, b| a.0.cmp(&b.0));
        for (name, path, is_dir) in children {
            let rel = if rel_prefix.is_empty() {
                name
            } else {
                format!("{rel_prefix}/{name}")
            };
            if is_dir {
                if depth < 6 {
                    queue.push_back((path, rel, depth + 1));
                }
            } else {
                out.push(rel);
                if out.len() >= WORKSPACE_FILES_MAX_COUNT {
                    break;
                }
            }
        }
    }
    out
}

async fn list_rex_ws_workspace_files(
    pool: &Arc<crate::rex::fs::RexFsPool>,
    host_id: &str,
    base_url: &str,
    session_id: &str,
    block_id: &str,
    cwd: &str,
) -> Result<Vec<String>> {
    let root = cwd.trim_end_matches('/');
    let root_path = if root.is_empty() { "/" } else { root };
    let mut out: Vec<String> = Vec::new();
    let mut queue: std::collections::VecDeque<(String, String, usize)> =
        std::collections::VecDeque::new();
    queue.push_back((root_path.to_string(), String::new(), 0));
    let mut visited_dirs: usize = 0;

    while let Some((dir, rel_prefix, depth)) = queue.pop_front() {
        if out.len() >= 1000 || visited_dirs >= 48 || depth > 4 {
            break;
        }
        visited_dirs += 1;
        let Ok(resp) = pool
            .list_dir(host_id, base_url, session_id, block_id, &dir, true, None)
            .await
        else {
            continue;
        };
        let mut entries = resp.entries;
        entries.sort_by(|a, b| a.name.cmp(&b.name));
        for ent in entries {
            let name = ent.name.trim_end_matches('/');
            if name.is_empty() || name == "." || name == ".." || name == ".DS_Store" {
                continue;
            }
            let rel = if rel_prefix.is_empty() {
                name.to_string()
            } else {
                format!("{rel_prefix}/{name}")
            };
            if ent.file {
                out.push(rel);
                if out.len() >= 1000 {
                    break;
                }
            } else if !should_skip_workspace_dir(name) && depth < 4 {
                let next_dir = if dir == "/" {
                    format!("/{name}")
                } else {
                    format!("{dir}/{name}")
                };
                queue.push_back((next_dir, rel, depth + 1));
            }
        }
    }
    Ok(out)
}

async fn list_remote_posix_workspace_files(
    backend: &Arc<Backend>,
    host_id: &str,
    cwd: &str,
) -> Result<Vec<String>> {
    let script = r#"
d="$1"
case "$d" in
  "~") d="$HOME" ;;
  "~/"*) d="$HOME/${d#~/}" ;;
esac
[ -d "$d" ] || exit 0
if command -v git >/dev/null 2>&1 && git -C "$d" rev-parse --is-inside-work-tree >/dev/null 2>&1; then
  git -C "$d" ls-files --cached --others --exclude-standard 2>/dev/null | head -n 2000
else
  cd "$d" && find . -maxdepth 5 \
    \( -name .git -o -name node_modules -o -name target -o -name build -o -name .build -o -name dist -o -name .gradle -o -name __pycache__ -o -name .venv -o -name .next -o -name DerivedData -o -name Pods \) -prune \
    -o -type f -print 2>/dev/null | sed 's|^\./||' | head -n 2000
fi
"#;
    let (_code, stdout) = backend
        .exec_host_shell(host_id, script, &[cwd], 8, 512 * 1024)
        .await?;
    let mut files: Vec<String> = String::from_utf8_lossy(&stdout)
        .lines()
        .map(|l| l.trim().trim_start_matches("./").to_string())
        .filter(|l| !l.is_empty() && !l.ends_with(".DS_Store"))
        .take(WORKSPACE_FILES_MAX_COUNT)
        .collect();
    files.sort();
    files.dedup();
    Ok(files)
}

async fn list_remote_windows_workspace_files(
    backend: &Arc<Backend>,
    host_id: &str,
    cwd: &str,
) -> Result<Vec<String>> {
    let escaped = cwd.replace('\'', "''");
    let ps = format!(
        r#"$d = '{escaped}'; if (-not (Test-Path -LiteralPath $d)) {{ exit 0 }}; $out = & git -C $d ls-files --cached --others --exclude-standard 2>$null; if ($LASTEXITCODE -eq 0 -and $out) {{ $out | Select-Object -First 2000 }} else {{ $root = (Resolve-Path -LiteralPath $d).Path.TrimEnd('\','/'); Get-ChildItem -LiteralPath $d -Recurse -File -Depth 4 -ErrorAction SilentlyContinue | Where-Object {{ $_.FullName -notmatch '\\(\.git|node_modules|target|build|\.build|dist|__pycache__|\.venv)\\' }} | Select-Object -First 2000 | ForEach-Object {{ $_.FullName.Substring($root.Length + 1).Replace('\','/') }} }}"#
    );
    let (_code, stdout) = backend
        .exec_host_powershell(host_id, &ps, 8, 512 * 1024)
        .await?;
    let mut files: Vec<String> = String::from_utf8_lossy(&stdout)
        .lines()
        .map(|l| l.trim().replace('\\', "/"))
        .filter(|l| !l.is_empty())
        .take(WORKSPACE_FILES_MAX_COUNT)
        .collect();
    files.sort();
    files.dedup();
    Ok(files)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pure_rust_local_discovery_and_incremental_tail_work_cross_platform() {
        let base = std::env::temp_dir().join(format!(
            "retty-agent-chat-local-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&base);
        let claude_dir = base.join(".claude").join("projects").join("demo");
        let agy_dir = base
            .join(".gemini")
            .join("antigravity-cli")
            .join("brain")
            .join("conv-1")
            .join(".system_generated")
            .join("logs");
        std::fs::create_dir_all(&claude_dir).unwrap();
        std::fs::create_dir_all(&agy_dir).unwrap();

        let claude_file = claude_dir.join("s1.jsonl");
        std::fs::write(
            &claude_file,
            "{\"type\":\"user\",\"cwd\":\"C:\\\\Users\\\\dev\\\\repo\",\"message\":{\"content\":\"Hello Windows\"}}\n",
        )
        .unwrap();
        let agy_file = agy_dir.join("transcript.jsonl");
        std::fs::write(
            &agy_file,
            "{\"step_index\":0,\"type\":\"USER_INPUT\",\"content\":\"<USER_REQUEST>Build Linux support</USER_REQUEST>\\nCommand Working Directory: /home/dev/repo\"}\n",
        )
        .unwrap();

        // Windows CWD match (case-insensitive & slash-normalized)
        let win_list = discover_local_sessions_in_home(
            &base,
            Some("c:/users/dev/repo"),
            AgentKind::Claude,
            None,
            &[],
        );
        assert_eq!(win_list.first().map(|c| c.agent), Some(AgentKind::Claude));
        assert!(win_list[0].cwd_match);

        // Linux CWD + agy hint
        let lin_list = discover_local_sessions_in_home(
            &base,
            Some("/home/dev/repo"),
            AgentKind::Agy,
            None,
            &[],
        );
        assert_eq!(lin_list.first().map(|c| c.agent), Some(AgentKind::Agy));
        assert!(lin_list[0].cwd_match);

        // Incremental tail: initial + append + truncation reset
        let (off1, reset1, chunk1) =
            tail_local_file(claude_file.to_str().unwrap(), 0, 1024, 1024).unwrap();
        assert!(!reset1);
        assert!(chunk1.contains("Hello Windows"));
        assert!(off1 > 0);

        use std::io::Write;
        let mut f = std::fs::OpenOptions::new().append(true).open(&claude_file).unwrap();
        writeln!(f, "{{\"type\":\"assistant\",\"message\":{{\"content\":[{{\"type\":\"text\",\"text\":\"Done\"}}]}}}}").unwrap();
        let (off2, reset2, chunk2) =
            tail_local_file(claude_file.to_str().unwrap(), off1, 1024, 1024).unwrap();
        assert!(!reset2);
        assert!(chunk2.contains("Done"));
        assert!(off2 > off1);

        let _ = std::fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn live_rex_ws_agent_chat_discovery_and_tail() {
        let Some(sock) = crate::rex::transport::discover_local_rex_socket() else {
            return;
        };
        let url = format!("unix://{}", sock.display());
        let (ctrl, _ev, _cl) = match crate::rex::control::ControlClient::connect(&url, None).await {
            Ok(c) => c,
            Err(_) => return,
        };
        let list: crate::rex::protocol::SessionList = match ctrl.call_as("session.list", None).await {
            Ok(l) => l,
            Err(_) => return,
        };
        let Some(sess) = list.sessions.first() else {
            return;
        };
        let attach: crate::rex::protocol::AttachResult = match ctrl
            .call_as(
                "session.attach",
                Some(serde_json::json!({ "session_id": sess.session_id })),
            )
            .await
        {
            Ok(a) => a,
            Err(_) => return,
        };
        let Some(block_id) = attach
            .view
            .windows
            .iter()
            .flat_map(|w| w.terminal_blocks())
            .next()
            .map(|b| b.block_id.clone())
        else {
            return;
        };

        let pool = crate::rex::fs::RexFsPool::new();
        let sessions = discover_rex_ws_sessions(
            &pool,
            "local-rex-ws-test",
            &url,
            &sess.session_id,
            &block_id,
            Some("/Users/zfu/proj/android_proj/retty"),
            AgentKind::Unknown,
            None,
            &[],
        )
        .await
        .expect("discover_rex_ws_sessions");
        eprintln!("rex ws discovered {} sessions", sessions.len());
        if let Some(first) = sessions.first() {
            eprintln!(
                "top session: {:?} {} ({} bytes) cwd={:?}",
                first.agent, first.title, first.file_bytes, first.cwd
            );
            let (off1, reset1, chunk1) = tail_rex_ws_file(
                &pool,
                "local-rex-ws-test",
                &url,
                &sess.session_id,
                &block_id,
                &first.path,
                0,
                64 * 1024,
            )
            .await
            .expect("tail_rex_ws_file initial");
            assert!(reset1);
            assert!(off1 > 0);
            assert!(!chunk1.is_empty());

            // Poll again at same offset -> zero-transfer skip when unchanged
            let (off2, reset2, chunk2) = tail_rex_ws_file(
                &pool,
                "local-rex-ws-test",
                &url,
                &sess.session_id,
                &block_id,
                &first.path,
                off1,
                64 * 1024,
            )
            .await
            .expect("tail_rex_ws_file unchanged");
            if off2 == off1 {
                assert!(!reset2);
                assert!(chunk2.is_empty());
            }
        }
    }

    #[test]
    fn list_local_workspace_files_handles_osc7_file_uri_and_skips_ignored_dirs() {
        let base = std::env::temp_dir().join(format!(
            "retty-ws-files-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("src")).unwrap();
        std::fs::create_dir_all(base.join("node_modules/pkg")).unwrap();
        std::fs::write(base.join("Cargo.toml"), "[package]").unwrap();
        std::fs::write(base.join("src/main.rs"), "fn main() {}").unwrap();
        std::fs::write(base.join("node_modules/pkg/index.js"), "").unwrap();

        let uri = format!("file://test-host{}", base.to_string_lossy());
        let files = list_local_workspace_files(&uri);
        assert!(files.contains(&"Cargo.toml".to_string()), "got: {files:?}");
        assert!(files.contains(&"src/main.rs".to_string()), "got: {files:?}");
        assert!(!files.iter().any(|f| f.contains("node_modules")));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn cwd_match_rank_handles_tilde_osc7_and_isolates_different_workspaces() {
        assert_eq!(
            cwd_match_rank(Some("/Users/zfu/proj/clipboardSync"), "~/proj/clipboardSync/"),
            2
        );
        assert_eq!(
            cwd_match_rank(
                Some("/Users/zfu/proj/clipboardSync"),
                "file://Mac.local/Users/zfu/proj/clipboardSync/"
            ),
            2
        );
        assert_eq!(
            cwd_match_rank(Some("/var/home/ps5/proj/clipboardSync"), "~/proj/clipboardSync"),
            2
        );
        assert_eq!(
            cwd_match_rank(
                Some("C:\\Users\\zfu\\proj\\clipboardSync"),
                "~/proj/clipboardSync"
            ),
            2
        );
        assert_eq!(
            cwd_match_rank(Some("/Users/zfu/proj/clipboardSync/ui"), "~/proj/clipboardSync"),
            1
        );
        // Must NEVER match a different workspace
        assert_eq!(
            cwd_match_rank(Some("/Users/zfu/proj/ios_proj/fuzhuo.me"), "~/proj/clipboardSync/"),
            0
        );
    }

    #[test]
    fn agy_history_jsonl_and_tilde_cwd_prevent_cross_workspace_hijack() {
        let base = std::env::temp_dir().join(format!(
            "retty-agy-ws-iso-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&base);
        let agy_cli = base.join(".gemini").join("antigravity-cli");
        let clip_logs = agy_cli
            .join("brain")
            .join("conv-clip")
            .join(".system_generated")
            .join("logs");
        let fuzhuo_logs = agy_cli
            .join("brain")
            .join("conv-fuzhuo")
            .join(".system_generated")
            .join("logs");
        std::fs::create_dir_all(&clip_logs).unwrap();
        std::fs::create_dir_all(&fuzhuo_logs).unwrap();

        let clip_ws = base.join("proj").join("clipboardSync");
        let fuzhuo_ws = base.join("proj").join("ios_proj").join("fuzhuo.me");

        // Write clipboardSync first (older), then fuzhuo.me second (newer)
        std::fs::write(
            clip_logs.join("transcript.jsonl"),
            "{\"step_index\":0,\"type\":\"USER_INPUT\",\"content\":\"<USER_REQUEST>Fix tray icon</USER_REQUEST>\"}\n",
        )
        .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(
            fuzhuo_logs.join("transcript.jsonl"),
            "{\"step_index\":0,\"type\":\"USER_INPUT\",\"content\":\"<USER_REQUEST>Update fuzhuo.me landing page</USER_REQUEST>\"}\n",
        )
        .unwrap();

        let hist = format!(
            "{{\"display\":\"Fix tray icon\",\"timestamp\":1000,\"workspace\":{},\"conversationId\":\"conv-clip\"}}\n{{\"display\":\"Update fuzhuo.me\",\"timestamp\":2000,\"workspace\":{},\"conversationId\":\"conv-fuzhuo\"}}\n",
            serde_json::to_string(&clip_ws.to_string_lossy().to_string()).unwrap(),
            serde_json::to_string(&fuzhuo_ws.to_string_lossy().to_string()).unwrap(),
        );
        std::fs::write(agy_cli.join("history.jsonl"), hist).unwrap();

        // Pane in ~/proj/clipboardSync/ MUST pick conv-clip even though conv-fuzhuo is newer
        let cands = discover_local_sessions_in_home(
            &base,
            Some("~/proj/clipboardSync/"),
            AgentKind::Agy,
            Some("Antigravity ~/proj/clipboardSync"),
            &[],
        );
        assert!(!cands.is_empty());
        assert_eq!(cands[0].id, "conv-clip", "got: {cands:?}");
        assert!(cands[0].cwd_match);

        // Pane in a brand-new workspace MUST NOT mark fuzhuo.me or clipboardSync as cwd_match
        let brand_new = discover_local_sessions_in_home(
            &base,
            Some("~/proj/brand_new_repo/"),
            AgentKind::Agy,
            Some("Antigravity ~/proj/brand_new_repo"),
            &[],
        );
        assert!(
            brand_new.iter().all(|c| !c.cwd_match && c.cwd.is_some()),
            "expected no workspace match, got: {brand_new:?}"
        );

        let _ = std::fs::remove_dir_all(&base);
    }
}
