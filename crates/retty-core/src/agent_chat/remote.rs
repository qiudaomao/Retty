//! Host-side discovery and incremental JSONL tailing across all Retty transports
//! (`local://`, `herdr-core` `machine.exec`, and `ssh://` via `russh` / OpenSSH).

use crate::agent_chat::model::{
    AgentConversationSnapshot, AgentKind, AgentSessionCandidate, AgentUsageSummary, QuotaWindow,
};
use crate::agent_chat::parser::{parse_transcript, IncrementalTranscriptParser};
use crate::state::host::Backend;
use anyhow::{anyhow, Context, Result};
use base64::Engine as _;
use serde::Deserialize;
use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet};
use std::hash::Hasher;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

fn hash_str_u64(s: &str) -> u64 {
    let mut h = DefaultHasher::new();
    h.write(s.as_bytes());
    h.finish()
}

static OPENCODE_CACHE_BASE: OnceLock<std::path::PathBuf> = OnceLock::new();

fn set_opencode_cache_base_from_quota_path(path: Option<&std::path::Path>) {
    if let Some(parent) = path.and_then(|p| p.parent()) {
        let _ = OPENCODE_CACHE_BASE.set(parent.to_path_buf());
    }
}

fn opencode_rex_cache_root() -> std::path::PathBuf {
    if let Some(base) = OPENCODE_CACHE_BASE.get() {
        return base.join("opencode-rex-cache");
    }
    dirs::cache_dir()
        .or_else(dirs::data_local_dir)
        .unwrap_or_else(std::env::temp_dir)
        .join("retty-opencode-rex-cache")
}

const FAST_INITIAL_BYTES: usize = 512_000;
const BACKWARD_CHUNK_BYTES_LOCAL: usize = 1_000_000;
const BACKWARD_CHUNK_BYTES_REMOTE: usize = 750_000;
const BACKWARD_GIANT_LINE_CAP: usize = 4_000_000;
const EXPAND_HISTORY_STEP_REMOTE: usize = 1_500_000;
const MAX_LOCAL_INITIAL_BYTES: usize = 12_000_000;
const MAX_INITIAL_BYTES: usize = 4_000_000;
const MAX_CHUNK_BYTES: usize = 4_000_000;
const MAX_CACHED_BUFFER_BYTES_LOCAL: usize = 24_000_000;
const MAX_CACHED_BUFFER_BYTES_REMOTE: usize = 16_000_000;
const QUOTA_CACHE_TTL_MS: u64 = 24 * 60 * 60 * 1000;
const AUTO_SLASH_USAGE_DEDUPE_MS: u64 = 5 * 60 * 1000;

fn now_epoch_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn default_quota_cache_path() -> Option<std::path::PathBuf> {
    #[cfg(any(target_os = "ios", target_os = "android"))]
    {
        None
    }
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    {
        dirs::config_dir().map(|d| d.join("retty").join("quota_cache.json"))
    }
}

/// In-memory incremental tail cache keyed by `(host_id, session_path)`, plus a persistent
/// per-`(host_id, AgentKind)` cache of scraped subscription quota windows (`5h`, `7d`) so
/// values captured from inner `/usage` or `/status` TUI screens remain visible after dismissal
/// and survive app restarts.
pub struct TranscriptTailCache {
    entries: Mutex<HashMap<(String, String), CachedTranscript>>,
    quotas: Mutex<HashMap<(String, AgentKind, String), CachedQuota>>,
    slash_usage_in_flight: Mutex<HashSet<(String, String)>>,
    slash_usage_last_auto: Mutex<HashMap<(String, String), Instant>>,
    pane_bindings: Mutex<HashMap<(String, String), PaneBindingState>>,
    quota_storage_path: Option<std::path::PathBuf>,
}

#[derive(Clone, Default)]
struct PaneBindingState {
    pane_pids: Vec<i32>,
    cwd: Option<String>,
    bound_session_id: Option<String>,
    bound_session_path: Option<String>,
    bound_cwd: Option<String>,
    bound_with_pids: bool,
    bound_with_exact_pid: bool,
    bound_with_cwd: bool,
    last_verify_at: Option<Instant>,
}

impl Default for TranscriptTailCache {
    fn default() -> Self {
        Self::with_storage_path(default_quota_cache_path())
    }
}

#[derive(Clone)]
struct CachedParsedSnapshot {
    content_gen: u64,
    content_hash: u64,
    content_len: usize,
    agent: AgentKind,
    session_id: String,
    fallback_title: String,
    is_working: bool,
    file_bytes: u64,
    snapshot: AgentConversationSnapshot,
}

#[derive(Clone, Default)]
struct CachedTranscript {
    byte_offset: u64,
    buffer: String,
    window_bytes: usize,
    /// Exact byte offset in the source file where `buffer` starts (`0` means beginning of file).
    buffer_start_offset: u64,
    content_gen: u64,
    parsed: Option<CachedParsedSnapshot>,
    incremental: Option<IncrementalTranscriptParser>,
    incremental_gen: u64,
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct CachedQuota {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    plan_label: Option<String>,
    #[serde(default)]
    quota_windows: Vec<QuotaWindow>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cost_label: Option<String>,
    #[serde(default)]
    updated_at_ms: u64,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct PersistedQuotaEntry {
    host_id: String,
    agent: AgentKind,
    #[serde(default)]
    quota_bucket: String,
    quota: CachedQuota,
}

impl TranscriptTailCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_storage_path(path: Option<std::path::PathBuf>) -> Self {
        set_opencode_cache_base_from_quota_path(path.as_deref());
        let mut initial_quotas: HashMap<(String, AgentKind, String), CachedQuota> = HashMap::new();
        if let Some(ref p) = path {
            if let Ok(raw) = std::fs::read_to_string(p) {
                if let Ok(list) = serde_json::from_str::<Vec<PersistedQuotaEntry>>(&raw) {
                    let now = now_epoch_ms();
                    for item in list {
                        if item.agent != AgentKind::Unknown
                            && !item.quota.quota_windows.is_empty()
                            && now.saturating_sub(item.quota.updated_at_ms) <= QUOTA_CACHE_TTL_MS
                        {
                            let bucket = if item.agent == AgentKind::Agy
                                && item.quota_bucket.is_empty()
                            {
                                "gemini".to_string()
                            } else {
                                item.quota_bucket
                            };
                            initial_quotas.insert((item.host_id, item.agent, bucket), item.quota);
                        }
                    }
                }
            }
        }
        Self {
            entries: Mutex::new(HashMap::new()),
            quotas: Mutex::new(initial_quotas),
            slash_usage_in_flight: Mutex::new(HashSet::new()),
            slash_usage_last_auto: Mutex::new(HashMap::new()),
            pane_bindings: Mutex::new(HashMap::new()),
            quota_storage_path: path,
        }
    }

    /// Track live OS PIDs associated with the pane's agent process.
    /// Returns `true` when a previously non-empty PID set has ZERO overlap with `current_pids`
    /// (meaning the previous agent process exited and a new agent process was started in this pane).
    pub fn pane_agent_pid_changed(
        &self,
        host_id: &str,
        block_id: &str,
        current_pids: &[i32],
    ) -> bool {
        let Ok(mut guard) = self.pane_bindings.lock() else {
            return false;
        };
        let key = (host_id.to_string(), block_id.to_string());
        let state = guard.entry(key).or_default();
        if current_pids.is_empty() {
            state.pane_pids.clear();
            return false;
        }
        let changed = !state.pane_pids.is_empty()
            && !state.pane_pids.iter().any(|p| current_pids.contains(p));
        state.pane_pids = current_pids.to_vec();
        changed
    }

    /// Evaluate whether the pane's current auto-binding must be dropped and re-discovered
    /// based on PID changes, late-arriving PIDs/CWD, directory changes, or CWD conflict
    /// against the bound transcript.
    pub fn evaluate_pane_binding_invalidation(
        &self,
        host_id: &str,
        block_id: &str,
        current_pids: &[i32],
        current_cwd: Option<&str>,
        current_session_path: Option<&str>,
    ) -> bool {
        let Ok(mut guard) = self.pane_bindings.lock() else {
            return false;
        };
        let key = (host_id.to_string(), block_id.to_string());
        let state = guard.entry(key).or_default();

        let cur_cwd = current_cwd
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let cur_path = current_session_path
            .map(str::trim)
            .filter(|s| !s.is_empty());

        let mut invalidate = false;

        // 1. Live agent process restarted (previous non-empty PID set has zero overlap).
        if !current_pids.is_empty()
            && !state.pane_pids.is_empty()
            && !state.pane_pids.iter().any(|p| current_pids.contains(p))
        {
            invalidate = true;
        }

        // 2. Pane working directory changed from a previously known directory.
        if let (Some(prev_c), Some(now_c)) = (state.cwd.as_deref(), cur_cwd) {
            if !paths_match_cwd(prev_c, now_c) {
                invalidate = true;
            }
        }

        // 3. Upgrade/reject an existing auto-binding when metadata arrives late or conflicts.
        if let Some(active_path) = cur_path {
            let matches_recorded = state
                .bound_session_path
                .as_deref()
                .is_some_and(|bp| bp == active_path);
            if matches_recorded {
                if !state.bound_with_pids && !current_pids.is_empty() {
                    invalidate = true;
                }
                if !state.bound_with_cwd && cur_cwd.is_some() {
                    invalidate = true;
                }
                if let (Some(bc), Some(now_c)) = (state.bound_cwd.as_deref(), cur_cwd) {
                    if !state.bound_with_exact_pid && !paths_match_cwd(bc, now_c) {
                        invalidate = true;
                    }
                }
            }
        }

        // Update tracked live pane metadata.
        if current_pids.is_empty() {
            state.pane_pids.clear();
        } else {
            state.pane_pids = current_pids.to_vec();
        }
        if let Some(now_c) = cur_cwd {
            state.cwd = Some(now_c.to_string());
        }

        invalidate
    }

    /// Record the provenance of an auto-discovered pane session binding (or clear it when unbound).
    #[allow(clippy::too_many_arguments)]
    pub fn record_pane_auto_binding(
        &self,
        host_id: &str,
        block_id: &str,
        session_id: Option<&str>,
        session_path: Option<&str>,
        bound_cwd: Option<&str>,
        pane_pids: &[i32],
        pane_cwd: Option<&str>,
        exact_pid: bool,
    ) {
        let Ok(mut guard) = self.pane_bindings.lock() else {
            return;
        };
        let key = (host_id.to_string(), block_id.to_string());
        let state = guard.entry(key).or_default();

        if !pane_pids.is_empty() {
            state.pane_pids = pane_pids.to_vec();
        }
        if let Some(c) = pane_cwd.map(str::trim).filter(|s| !s.is_empty()) {
            state.cwd = Some(c.to_string());
        }

        if let Some(path) = session_path.map(str::trim).filter(|s| !s.is_empty()) {
            state.bound_session_id = session_id
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from);
            state.bound_session_path = Some(path.to_string());
            state.bound_cwd = bound_cwd
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from);
            state.bound_with_pids = !pane_pids.is_empty();
            state.bound_with_exact_pid = exact_pid;
            state.bound_with_cwd = pane_cwd.is_some_and(|s| !s.trim().is_empty());
            state.last_verify_at = Some(Instant::now());
        } else {
            state.bound_session_id = None;
            state.bound_session_path = None;
            state.bound_cwd = None;
            state.bound_with_pids = false;
            state.bound_with_exact_pid = false;
            state.bound_with_cwd = false;
        }
    }

    /// Returns `true` if `session_path` was bound to this pane via a deterministic OS-level PID match.
    pub fn is_binding_exact_pid(&self, host_id: &str, block_id: &str, session_path: &str) -> bool {
        let Ok(guard) = self.pane_bindings.lock() else {
            return false;
        };
        guard
            .get(&(host_id.to_string(), block_id.to_string()))
            .is_some_and(|st| {
                st.bound_with_exact_pid
                    && st.bound_session_path.as_deref() == Some(session_path)
            })
    }

    /// Check whether at least `min_interval` has elapsed since the last binding verification probe.
    pub fn should_verify_binding_now(
        &self,
        host_id: &str,
        block_id: &str,
        min_interval: std::time::Duration,
    ) -> bool {
        let Ok(guard) = self.pane_bindings.lock() else {
            return false;
        };
        guard
            .get(&(host_id.to_string(), block_id.to_string()))
            .and_then(|st| st.last_verify_at)
            .is_none_or(|t| t.elapsed() >= min_interval)
    }

    /// Record that a binding verification check just ran for `(host_id, block_id)`.
    pub fn mark_binding_verified(&self, host_id: &str, block_id: &str) {
        if let Ok(mut guard) = self.pane_bindings.lock() {
            let state = guard
                .entry((host_id.to_string(), block_id.to_string()))
                .or_default();
            state.last_verify_at = Some(Instant::now());
        }
    }

    fn persist_quotas_locked(&self, map: &HashMap<(String, AgentKind, String), CachedQuota>) {
        let Some(ref path) = self.quota_storage_path else {
            return;
        };
        let now = now_epoch_ms();
        let entries: Vec<PersistedQuotaEntry> = map
            .iter()
            .filter(|((_, agent, _), q)| {
                *agent != AgentKind::Unknown
                    && !q.quota_windows.is_empty()
                    && now.saturating_sub(q.updated_at_ms) <= QUOTA_CACHE_TTL_MS
            })
            .map(|((host_id, agent, bucket), quota)| PersistedQuotaEntry {
                host_id: host_id.clone(),
                agent: *agent,
                quota_bucket: bucket.clone(),
                quota: quota.clone(),
            })
            .collect();
        let Ok(json) = serde_json::to_string_pretty(&entries) else {
            return;
        };
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let tmp = path.with_extension("json.tmp");
        if std::fs::write(&tmp, json).is_ok() {
            let _ = std::fs::rename(&tmp, path);
        }
    }

    async fn parse_virtual_jsonl_cached(
        &self,
        host_id: &str,
        session_path: &str,
        agent: AgentKind,
        eff_sid: &str,
        fallback_title: &str,
        jsonl: String,
        is_working: bool,
        force_reload: bool,
    ) -> Result<AgentConversationSnapshot> {
        let key = (host_id.to_string(), session_path.to_string());
        let content_len = jsonl.len();
        let file_bytes = content_len as u64;
        let content_hash = hash_str_u64(&jsonl);

        if !force_reload {
            if let Ok(guard) = self.entries.lock() {
                if let Some(cached) = guard.get(&key).and_then(|e| e.parsed.as_ref()) {
                    if cached.content_hash == content_hash
                        && cached.content_len == content_len
                        && cached.agent == agent
                        && cached.session_id == eff_sid
                        && cached.fallback_title == fallback_title
                        && cached.is_working == is_working
                        && cached.file_bytes == file_bytes
                    {
                        return Ok(cached.snapshot.clone());
                    }
                }
            }
        }

        let sid_owned = eff_sid.to_string();
        let path_owned = session_path.to_string();
        let title_owned = fallback_title.to_string();
        let snap = tokio::task::spawn_blocking(move || {
            parse_transcript(
                agent,
                &sid_owned,
                &path_owned,
                &title_owned,
                &jsonl,
                file_bytes,
                is_working,
            )
        })
        .await
        .map_err(|e| anyhow!("Transcript parse task failed: {e}"))?;

        if let Ok(mut guard) = self.entries.lock() {
            let entry = guard.entry(key).or_default();
            entry.content_gen = entry.content_gen.wrapping_add(1);
            entry.byte_offset = file_bytes;
            entry.incremental = None;
            entry.parsed = Some(CachedParsedSnapshot {
                content_gen: entry.content_gen,
                content_hash,
                content_len,
                agent,
                session_id: eff_sid.to_string(),
                fallback_title: fallback_title.to_string(),
                is_working,
                file_bytes,
                snapshot: snap.clone(),
            });
        }

        Ok(snap)
    }

    #[allow(clippy::too_many_arguments)]
    async fn apply_tail_and_parse(
        &self,
        host_id: &str,
        session_id: &str,
        session_path: &str,
        agent: AgentKind,
        fallback_title: &str,
        is_working: bool,
        prev_offset: u64,
        tail: TailReadResult,
        target_init_bytes: usize,
        max_buffer_cap: usize,
    ) -> Result<AgentConversationSnapshot> {
        let TailReadResult {
            file_bytes,
            start_offset,
            reset,
            chunk: chunk_text,
        } = tail;

        enum ParseWork {
            CacheHit(AgentConversationSnapshot),
            RebuildFromEvents {
                content_gen: u64,
                buffer_start_offset: u64,
                can_load_earlier: bool,
                parser: IncrementalTranscriptParser,
            },
            IncrementalAppend {
                content_gen: u64,
                buffer_start_offset: u64,
                can_load_earlier: bool,
                parser: IncrementalTranscriptParser,
                appended: String,
            },
            FullParse {
                content_gen: u64,
                buffer_start_offset: u64,
                can_load_earlier: bool,
                full_text: String,
            },
        }

        let key = (host_id.to_string(), session_path.to_string());
        let work = {
            let mut guard = self
                .entries
                .lock()
                .map_err(|_| anyhow!("Transcript cache lock poisoned"))?;
            let entry = guard.entry(key.clone()).or_default();
            let prev_gen = entry.content_gen;
            let mut buffer_changed = false;
            let mut was_reset = false;
            let mut was_trimmed = false;
            let mut appended = String::new();

            if reset || prev_offset == 0 {
                if reset || file_bytes >= entry.byte_offset {
                    let same_empty = !reset
                        && entry.byte_offset == 0
                        && file_bytes == 0
                        && entry.buffer.is_empty()
                        && chunk_text.is_empty()
                        && entry.parsed.is_some();
                    if !same_empty {
                        entry.buffer = chunk_text;
                        entry.byte_offset = file_bytes;
                        entry.window_bytes = target_init_bytes.max(FAST_INITIAL_BYTES);
                        entry.buffer_start_offset = start_offset;
                        entry.content_gen = entry.content_gen.wrapping_add(1);
                        entry.parsed = None;
                        entry.incremental = None;
                        buffer_changed = true;
                        was_reset = true;
                    }
                }
            } else if entry.byte_offset == prev_offset {
                if !chunk_text.is_empty() {
                    if !entry.buffer.is_empty() && !entry.buffer.ends_with('\n') {
                        entry.buffer.push('\n');
                        appended.push('\n');
                    }
                    entry.buffer.push_str(&chunk_text);
                    appended.push_str(&chunk_text);
                    buffer_changed = true;
                    // Keep memory bounded on ultra-long sessions by trimming oldest lines cleanly
                    if entry.buffer.len() > max_buffer_cap {
                        let trim_at = entry.buffer.len() - max_buffer_cap;
                        if let Some(nl) = entry.buffer[trim_at..].find('\n') {
                            let drained = trim_at + nl + 1;
                            entry.buffer.drain(..drained);
                            entry.buffer_start_offset =
                                entry.buffer_start_offset.saturating_add(drained as u64);
                            was_trimmed = true;
                        }
                    }
                    entry.content_gen = entry.content_gen.wrapping_add(1);
                    entry.parsed = None;
                    if was_trimmed {
                        entry.incremental = None;
                    }
                }
                entry.byte_offset = file_bytes;
            } else if file_bytes > entry.byte_offset
                && prev_offset < entry.byte_offset
                && !chunk_text.is_empty()
            {
                // A concurrent tail already appended up to `entry.byte_offset`; only append the
                // strictly newer bytes beyond `entry.byte_offset` so lines are never duplicated.
                let overlap = (entry.byte_offset - prev_offset) as usize;
                if overlap < chunk_text.len() && chunk_text.is_char_boundary(overlap) {
                    let tail_slice = &chunk_text[overlap..];
                    if !tail_slice.is_empty() {
                        if !entry.buffer.is_empty() && !entry.buffer.ends_with('\n') {
                            entry.buffer.push('\n');
                            appended.push('\n');
                        }
                        entry.buffer.push_str(tail_slice);
                        appended.push_str(tail_slice);
                        buffer_changed = true;
                        if entry.buffer.len() > max_buffer_cap {
                            let trim_at = entry.buffer.len() - max_buffer_cap;
                            if let Some(nl) = entry.buffer[trim_at..].find('\n') {
                                let drained = trim_at + nl + 1;
                                entry.buffer.drain(..drained);
                                entry.buffer_start_offset =
                                    entry.buffer_start_offset.saturating_add(drained as u64);
                                was_trimmed = true;
                            }
                        }
                        entry.content_gen = entry.content_gen.wrapping_add(1);
                        entry.parsed = None;
                        if was_trimmed {
                            entry.incremental = None;
                        }
                    }
                    entry.byte_offset = file_bytes;
                }
            }

            let cur_gen = entry.content_gen;
            let start_off = entry.buffer_start_offset;
            let can_load_earlier = start_off > 0 && entry.buffer.len() < max_buffer_cap;
            if !buffer_changed {
                if let Some(cached) = entry.parsed.as_ref() {
                    if cached.content_gen == cur_gen
                        && cached.agent == agent
                        && cached.session_id == session_id
                        && cached.fallback_title == fallback_title
                        && cached.is_working == is_working
                        && cached.file_bytes == file_bytes
                    {
                        ParseWork::CacheHit(cached.snapshot.clone())
                    } else if let Some(parser) = entry.incremental.as_ref().filter(|p| {
                        entry.incremental_gen == cur_gen && p.requested_agent() == agent
                    }) {
                        ParseWork::RebuildFromEvents {
                            content_gen: cur_gen,
                            buffer_start_offset: start_off,
                            can_load_earlier,
                            parser: parser.clone(),
                        }
                    } else {
                        ParseWork::FullParse {
                            content_gen: cur_gen,
                            buffer_start_offset: start_off,
                            can_load_earlier,
                            full_text: entry.buffer.clone(),
                        }
                    }
                } else if let Some(parser) = entry.incremental.as_ref().filter(|p| {
                    entry.incremental_gen == cur_gen && p.requested_agent() == agent
                }) {
                    ParseWork::RebuildFromEvents {
                        content_gen: cur_gen,
                        buffer_start_offset: start_off,
                        can_load_earlier,
                        parser: parser.clone(),
                    }
                } else {
                    ParseWork::FullParse {
                        content_gen: cur_gen,
                        buffer_start_offset: start_off,
                        can_load_earlier,
                        full_text: entry.buffer.clone(),
                    }
                }
            } else if !was_reset
                && !was_trimmed
                && entry
                    .incremental
                    .as_ref()
                    .is_some_and(|p| entry.incremental_gen == prev_gen && p.requested_agent() == agent)
            {
                let parser = entry.incremental.take().unwrap();
                ParseWork::IncrementalAppend {
                    content_gen: cur_gen,
                    buffer_start_offset: start_off,
                    can_load_earlier,
                    parser,
                    appended,
                }
            } else {
                ParseWork::FullParse {
                    content_gen: cur_gen,
                    buffer_start_offset: start_off,
                    can_load_earlier,
                    full_text: entry.buffer.clone(),
                }
            }
        };

        let sid_owned = session_id.to_string();
        let path_owned = session_path.to_string();
        let title_owned = fallback_title.to_string();

        let (content_gen, updated_parser, mut snap) = match work {
            ParseWork::CacheHit(snap) => return Ok(snap),
            ParseWork::RebuildFromEvents {
                content_gen,
                buffer_start_offset,
                can_load_earlier,
                parser,
            } => {
                let mut snap = tokio::task::spawn_blocking(move || {
                    parser.build_snapshot(&sid_owned, &path_owned, &title_owned, file_bytes, is_working)
                })
                .await
                .map_err(|e| anyhow!("Transcript rebuild task failed: {e}"))?;
                snap.has_earlier_history = can_load_earlier;
                snap.earlier_bytes = if can_load_earlier { buffer_start_offset } else { 0 };
                (content_gen, None, snap)
            }
            ParseWork::IncrementalAppend {
                content_gen,
                buffer_start_offset,
                can_load_earlier,
                mut parser,
                appended,
            } => {
                let (parser, mut snap) = tokio::task::spawn_blocking(move || {
                    parser.feed_chunk(&appended);
                    let snap = parser.build_snapshot(
                        &sid_owned,
                        &path_owned,
                        &title_owned,
                        file_bytes,
                        is_working,
                    );
                    (parser, snap)
                })
                .await
                .map_err(|e| anyhow!("Incremental transcript parse task failed: {e}"))?;
                snap.has_earlier_history = can_load_earlier;
                snap.earlier_bytes = if can_load_earlier { buffer_start_offset } else { 0 };
                (content_gen, Some(parser), snap)
            }
            ParseWork::FullParse {
                content_gen,
                buffer_start_offset,
                can_load_earlier,
                full_text,
            } => {
                let (parser_opt, mut snap) = tokio::task::spawn_blocking(move || {
                    if let Some(parser) = IncrementalTranscriptParser::new(agent, &full_text) {
                        let snap = parser.build_snapshot(
                            &sid_owned,
                            &path_owned,
                            &title_owned,
                            file_bytes,
                            is_working,
                        );
                        (Some(parser), snap)
                    } else {
                        let snap = parse_transcript(
                            agent,
                            &sid_owned,
                            &path_owned,
                            &title_owned,
                            &full_text,
                            file_bytes,
                            is_working,
                        );
                        (None, snap)
                    }
                })
                .await
                .map_err(|e| anyhow!("Transcript parse task failed: {e}"))?;
                snap.has_earlier_history = can_load_earlier;
                snap.earlier_bytes = if can_load_earlier { buffer_start_offset } else { 0 };
                (content_gen, parser_opt, snap)
            }
        };

        let _ = &mut snap;
        if let Ok(mut guard) = self.entries.lock() {
            if let Some(entry) = guard.get_mut(&key) {
                if entry.content_gen == content_gen {
                    if let Some(parser) = updated_parser {
                        entry.incremental = Some(parser);
                        entry.incremental_gen = content_gen;
                    }
                    entry.parsed = Some(CachedParsedSnapshot {
                        content_gen,
                        content_hash: 0,
                        content_len: entry.buffer.len(),
                        agent,
                        session_id: session_id.to_string(),
                        fallback_title: fallback_title.to_string(),
                        is_working,
                        file_bytes,
                        snapshot: snap.clone(),
                    });
                }
            }
        }

        Ok(snap)
    }

    /// Prepend an earlier byte-range chunk `[start_offset, end_offset)` before the cached buffer
    /// and parse only the newly prepended bytes incrementally (falling back to full parse for
    /// tree-structured formats).
    #[allow(clippy::too_many_arguments)]
    async fn apply_prepend_and_parse(
        &self,
        host_id: &str,
        session_id: &str,
        session_path: &str,
        agent: AgentKind,
        fallback_title: &str,
        is_working: bool,
        range: RangeReadResult,
        max_buffer_cap: usize,
    ) -> Result<AgentConversationSnapshot> {
        enum PrependWork {
            CacheHit(AgentConversationSnapshot),
            IncrementalPrepend {
                content_gen: u64,
                buffer_start_offset: u64,
                can_load_earlier: bool,
                file_bytes: u64,
                parser: IncrementalTranscriptParser,
                prepended: String,
            },
            FullParse {
                content_gen: u64,
                buffer_start_offset: u64,
                can_load_earlier: bool,
                file_bytes: u64,
                full_text: String,
            },
        }

        let key = (host_id.to_string(), session_path.to_string());
        let work = {
            let mut guard = self
                .entries
                .lock()
                .map_err(|_| anyhow!("Transcript cache lock poisoned"))?;
            let entry = guard.entry(key.clone()).or_default();
            let prev_gen = entry.content_gen;
            let file_bytes = entry.byte_offset.max(range.file_bytes);

            // Slice off any overlap if a concurrent prepend already moved `buffer_start_offset` earlier.
            let mut prepended = if range.end_offset == entry.buffer_start_offset {
                range.chunk
            } else if range.start_offset < entry.buffer_start_offset
                && range.end_offset > entry.buffer_start_offset
            {
                let keep = (entry.buffer_start_offset - range.start_offset) as usize;
                if keep <= range.chunk.len() && range.chunk.is_char_boundary(keep) {
                    range.chunk[..keep].to_string()
                } else {
                    String::new()
                }
            } else {
                String::new()
            };

            let start_moved = range.start_offset < entry.buffer_start_offset;
            if start_moved {
                if !prepended.is_empty() {
                    let mut combined =
                        String::with_capacity(prepended.len() + 1 + entry.buffer.len());
                    combined.push_str(&prepended);
                    if !combined.ends_with('\n') && !entry.buffer.is_empty() {
                        combined.push('\n');
                        prepended.push('\n');
                    }
                    combined.push_str(&entry.buffer);
                    entry.buffer = combined;
                }
                entry.buffer_start_offset = range.start_offset;
                entry.window_bytes = entry.buffer.len().max(entry.window_bytes);
                entry.content_gen = entry.content_gen.wrapping_add(1);
                entry.parsed = None;
            }

            let cur_gen = entry.content_gen;
            let start_off = entry.buffer_start_offset;
            let can_load_earlier = start_off > 0 && entry.buffer.len() < max_buffer_cap;

            if !start_moved {
                if let Some(cached) = entry.parsed.as_ref() {
                    let mut snap = cached.snapshot.clone();
                    snap.has_earlier_history = can_load_earlier;
                    snap.earlier_bytes = if can_load_earlier { start_off } else { 0 };
                    PrependWork::CacheHit(snap)
                } else {
                    PrependWork::FullParse {
                        content_gen: cur_gen,
                        buffer_start_offset: start_off,
                        can_load_earlier,
                        file_bytes,
                        full_text: entry.buffer.clone(),
                    }
                }
            } else if entry
                .incremental
                .as_ref()
                .is_some_and(|p| entry.incremental_gen == prev_gen && p.requested_agent() == agent)
            {
                let parser = entry.incremental.take().unwrap();
                PrependWork::IncrementalPrepend {
                    content_gen: cur_gen,
                    buffer_start_offset: start_off,
                    can_load_earlier,
                    file_bytes,
                    parser,
                    prepended,
                }
            } else {
                PrependWork::FullParse {
                    content_gen: cur_gen,
                    buffer_start_offset: start_off,
                    can_load_earlier,
                    file_bytes,
                    full_text: entry.buffer.clone(),
                }
            }
        };

        let sid_owned = session_id.to_string();
        let path_owned = session_path.to_string();
        let title_owned = fallback_title.to_string();

        let (content_gen, file_bytes, updated_parser, snap) = match work {
            PrependWork::CacheHit(snap) => return Ok(snap),
            PrependWork::IncrementalPrepend {
                content_gen,
                buffer_start_offset,
                can_load_earlier,
                file_bytes,
                mut parser,
                prepended,
            } => {
                let (parser, mut snap) = tokio::task::spawn_blocking(move || {
                    parser.prepend_chunk(&prepended);
                    let snap = parser.build_snapshot(
                        &sid_owned,
                        &path_owned,
                        &title_owned,
                        file_bytes,
                        is_working,
                    );
                    (parser, snap)
                })
                .await
                .map_err(|e| anyhow!("Incremental prepend parse task failed: {e}"))?;
                snap.has_earlier_history = can_load_earlier;
                snap.earlier_bytes = if can_load_earlier { buffer_start_offset } else { 0 };
                (content_gen, file_bytes, Some(parser), snap)
            }
            PrependWork::FullParse {
                content_gen,
                buffer_start_offset,
                can_load_earlier,
                file_bytes,
                full_text,
            } => {
                let (parser_opt, mut snap) = tokio::task::spawn_blocking(move || {
                    if let Some(parser) = IncrementalTranscriptParser::new(agent, &full_text) {
                        let snap = parser.build_snapshot(
                            &sid_owned,
                            &path_owned,
                            &title_owned,
                            file_bytes,
                            is_working,
                        );
                        (Some(parser), snap)
                    } else {
                        let snap = parse_transcript(
                            agent,
                            &sid_owned,
                            &path_owned,
                            &title_owned,
                            &full_text,
                            file_bytes,
                            is_working,
                        );
                        (None, snap)
                    }
                })
                .await
                .map_err(|e| anyhow!("Prepend full parse task failed: {e}"))?;
                snap.has_earlier_history = can_load_earlier;
                snap.earlier_bytes = if can_load_earlier { buffer_start_offset } else { 0 };
                (content_gen, file_bytes, parser_opt, snap)
            }
        };

        if let Ok(mut guard) = self.entries.lock() {
            if let Some(entry) = guard.get_mut(&key) {
                if entry.content_gen == content_gen {
                    if let Some(parser) = updated_parser {
                        entry.incremental = Some(parser);
                        entry.incremental_gen = content_gen;
                    }
                    entry.parsed = Some(CachedParsedSnapshot {
                        content_gen,
                        content_hash: 0,
                        content_len: entry.buffer.len(),
                        agent,
                        session_id: session_id.to_string(),
                        fallback_title: fallback_title.to_string(),
                        is_working,
                        file_bytes,
                        snapshot: snap.clone(),
                    });
                }
            }
        }

        Ok(snap)
    }

    pub fn clear_for_host(&self, host_id: &str) {
        if let Ok(mut guard) = self.entries.lock() {
            guard.retain(|(h, _), _| h != host_id);
        }
        if let Ok(mut guard) = self.quotas.lock() {
            let before = guard.len();
            guard.retain(|(h, _, _), _| h != host_id);
            if guard.len() != before {
                self.persist_quotas_locked(&guard);
            }
        }
        if let Ok(mut guard) = self.slash_usage_in_flight.lock() {
            guard.retain(|(h, _)| h != host_id);
        }
        if let Ok(mut guard) = self.slash_usage_last_auto.lock() {
            guard.retain(|(h, _), _| h != host_id);
        }
    }

    pub fn reset_path(&self, host_id: &str, session_path: &str) {
        if let Ok(mut guard) = self.entries.lock() {
            guard.remove(&(host_id.to_string(), session_path.to_string()));
        }
    }

    fn preserve_reset_hints(prev: Option<&CachedQuota>, incoming: &mut [QuotaWindow]) {
        let Some(prev) = prev else {
            return;
        };
        if now_epoch_ms().saturating_sub(prev.updated_at_ms) > QUOTA_CACHE_TTL_MS {
            return;
        }
        for w in incoming.iter_mut() {
            if w.reset_hint.is_none() && w.used_percent > 0 {
                if let Some(prev_rh) = prev
                    .quota_windows
                    .iter()
                    .find(|pw| pw.label == w.label)
                    .and_then(|pw| pw.reset_hint.as_ref())
                {
                    w.reset_hint = Some(prev_rh.clone());
                }
            }
        }
    }

    /// Store freshly scraped quota windows (e.g. from inner `/usage` or `/status`).
    pub fn store_quota(
        &self,
        host_id: &str,
        agent: AgentKind,
        active_model: Option<&str>,
        plan_label: Option<String>,
        mut quota_windows: Vec<QuotaWindow>,
        cost_label: Option<String>,
    ) {
        if agent == AgentKind::Unknown || quota_windows.is_empty() {
            return;
        }
        if let Ok(mut guard) = self.quotas.lock() {
            let bucket = super::agy_quota_bucket(agent, active_model).to_string();
            let key = (host_id.to_string(), agent, bucket);
            let existing = guard.get(&key);
            Self::preserve_reset_hints(existing, &mut quota_windows);
            let existing_cost = existing.and_then(|c| c.cost_label.clone());
            let existing_plan = existing.and_then(|c| c.plan_label.clone());
            guard.insert(
                key,
                CachedQuota {
                    plan_label: plan_label.or(existing_plan),
                    quota_windows,
                    cost_label: cost_label.or(existing_cost),
                    updated_at_ms: now_epoch_ms(),
                },
            );
            self.persist_quotas_locked(&guard);
        }
    }

    /// Guard an inner `/usage` or `/status` PTY scrape so concurrent triggers never collide
    /// on the same pane, and automatic post-conversation runs skip if already scraped recently.
    pub fn try_begin_slash_usage_probe(
        &self,
        host_id: &str,
        block_id: &str,
        agent: AgentKind,
        active_model: Option<&str>,
        manual: bool,
    ) -> bool {
        let pane_key = (host_id.to_string(), block_id.to_string());
        if !manual {
            let now = now_epoch_ms();
            let bucket = super::agy_quota_bucket(agent, active_model).to_string();
            if let Ok(quotas) = self.quotas.lock() {
                if let Some(cached) = quotas.get(&(host_id.to_string(), agent, bucket)) {
                    if now.saturating_sub(cached.updated_at_ms) < AUTO_SLASH_USAGE_DEDUPE_MS {
                        return false;
                    }
                }
            }
            if let Ok(last) = self.slash_usage_last_auto.lock() {
                if let Some(ts) = last.get(&pane_key) {
                    if ts.elapsed().as_millis() < AUTO_SLASH_USAGE_DEDUPE_MS as u128 {
                        return false;
                    }
                }
            }
        }
        let Ok(mut in_flight) = self.slash_usage_in_flight.lock() else {
            return false;
        };
        if !in_flight.insert(pane_key.clone()) {
            return false;
        }
        if !manual {
            if let Ok(mut last) = self.slash_usage_last_auto.lock() {
                last.insert(pane_key, Instant::now());
            }
        }
        true
    }

    pub fn finish_slash_usage_probe(&self, host_id: &str, block_id: &str) {
        if let Ok(mut in_flight) = self.slash_usage_in_flight.lock() {
            in_flight.remove(&(host_id.to_string(), block_id.to_string()));
        }
    }

    /// Persist freshly scraped `5h` / `7d` quota windows (and plan badge) for `(host_id, agent, bucket)`,
    /// or backfill them from the cache when the `/usage` TUI screen is no longer open.
    pub fn merge_and_cache_quota(
        &self,
        host_id: &str,
        agent: AgentKind,
        active_model: Option<&str>,
        usage: &mut Option<AgentUsageSummary>,
    ) {
        if agent == AgentKind::Unknown {
            return;
        }
        let model_hint = active_model.or_else(|| usage.as_ref().and_then(|u| u.model.as_deref()));
        let bucket = super::agy_quota_bucket(agent, model_hint).to_string();
        let key = (host_id.to_string(), agent, bucket);
        let Ok(mut guard) = self.quotas.lock() else {
            return;
        };

        let has_fresh_quota = usage
            .as_ref()
            .is_some_and(|u| !u.quota_windows.is_empty());

        if has_fresh_quota {
            if let Some(u) = usage.as_mut() {
                Self::preserve_reset_hints(guard.get(&key), &mut u.quota_windows);
                let changed = guard.get(&key).map_or(true, |prev| {
                    prev.quota_windows != u.quota_windows
                        || prev.plan_label != u.plan_label
                        || prev.cost_label != u.cost_label
                });
                guard.insert(
                    key,
                    CachedQuota {
                        plan_label: u.plan_label.clone(),
                        quota_windows: u.quota_windows.clone(),
                        cost_label: u.cost_label.clone(),
                        updated_at_ms: now_epoch_ms(),
                    },
                );
                if changed {
                    self.persist_quotas_locked(&guard);
                }
            }
            return;
        }

        if let Some(cached) = guard.get(&key) {
            if now_epoch_ms().saturating_sub(cached.updated_at_ms) <= QUOTA_CACHE_TTL_MS
                && !cached.quota_windows.is_empty()
            {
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

/// Result of discovering transcript sessions for a host pane, including any deterministic
/// OS-level PID-to-session mapping (`exact_session_id`) when available.
#[derive(Clone, Debug, Default, serde::Serialize, Deserialize)]
pub struct SessionDiscoveryResult {
    #[serde(default)]
    pub candidates: Vec<AgentSessionCandidate>,
    /// Deterministic OS-level session ID pinned to this pane's live process PID
    /// (e.g. `~/.claude/sessions/<pid>.json` for Claude Code, or open
    /// `~/.gemini/antigravity-cli/presence/<uuid>.lock` FD for Antigravity).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exact_session_id: Option<String>,
}

/// Fast local lookup of `~/.claude/sessions/<pid>.json` for the given live PIDs.
/// Returns `(session_id, optional_cwd)` when found.
pub fn resolve_local_claude_session_for_pids(
    home: &std::path::Path,
    pane_pids: &[i32],
) -> Option<(String, Option<String>)> {
    let sess_dir = home.join(".claude").join("sessions");
    for &pid in pane_pids {
        if pid <= 0 {
            continue;
        }
        let p = sess_dir.join(format!("{pid}.json"));
        let Ok(raw) = std::fs::read_to_string(&p) else {
            continue;
        };
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw) else {
            continue;
        };
        if let Some(sid) = v
            .get("sessionId")
            .and_then(|x| x.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let cwd = v
                .get("cwd")
                .and_then(|x| x.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from);
            return Some((sid.to_string(), cwd));
        }
    }
    None
}

/// Best-effort local lookup of Antigravity (`agy`) exact conversation ID via open
/// `~/.gemini/antigravity-cli/presence/<uuid>.lock` file descriptors held by `pane_pids`.
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub fn resolve_local_agy_session_for_pids(pane_pids: &[i32]) -> Option<String> {
    let extract_lock_id = |path: &str| -> Option<String> {
        let marker = "/presence/";
        let pos = path.find(marker)?;
        let rest = &path[pos + marker.len()..];
        let id = rest.strip_suffix(".lock")?;
        if !id.is_empty() && !id.contains('/') && !id.contains('\\') {
            Some(id.to_string())
        } else {
            None
        }
    };

    #[cfg(target_os = "linux")]
    {
        for &pid in pane_pids {
            if pid <= 0 {
                continue;
            }
            let fd_dir = format!("/proc/{pid}/fd");
            if let Ok(entries) = std::fs::read_dir(&fd_dir) {
                for ent in entries.flatten() {
                    if let Ok(target) = std::fs::read_link(ent.path()) {
                        let s = target.to_string_lossy();
                        if s.contains("antigravity") {
                            if let Some(id) = extract_lock_id(&s) {
                                return Some(id);
                            }
                        }
                    }
                }
            }
        }
    }

    #[cfg(target_os = "macos")]
    {
        let valid_pids: Vec<String> = pane_pids
            .iter()
            .copied()
            .filter(|&p| p > 0)
            .take(8)
            .map(|p| p.to_string())
            .collect();
        if !valid_pids.is_empty() {
            let lsof_bin = if std::path::Path::new("/usr/sbin/lsof").is_file() {
                "/usr/sbin/lsof"
            } else {
                "lsof"
            };
            // Parse stdout even when `lsof` exits non-zero (rc=1): `pane_pids` commonly
            // includes root-owned ancestors such as `/usr/bin/login`, which causes `lsof`
            // to emit all readable user PIDs and still exit 1.
            if let Ok(out) = std::process::Command::new(lsof_bin)
                .args(["-nP", "-Fn", "-p", &valid_pids.join(",")])
                .output()
            {
                let stdout = String::from_utf8_lossy(&out.stdout);
                for line in stdout.lines() {
                    if let Some(path) = line.strip_prefix('n') {
                        if path.contains("antigravity") {
                            if let Some(id) = extract_lock_id(path) {
                                return Some(id);
                            }
                        }
                    }
                }
            }
        }
    }

    None
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub fn resolve_local_agy_session_for_pids(_pane_pids: &[i32]) -> Option<String> {
    None
}

#[cfg(any(test, target_os = "macos", target_os = "linux"))]
fn omp_session_id_from_path(path: &std::path::Path) -> Option<String> {
    if path.is_file() {
        for line in read_head_lines(path, 65_536) {
            let trimmed = line.trim();
            if !trimmed.starts_with('{') {
                continue;
            }
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(trimmed) {
                if v.get("type").and_then(|x| x.as_str()) == Some("session") {
                    if let Some(id) = v
                        .get("id")
                        .and_then(|x| x.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        return Some(id.to_string());
                    }
                }
            }
        }
    }
    let stem = path.file_stem()?.to_str()?.trim();
    if stem.is_empty() {
        return None;
    }
    let derived = stem
        .rsplit_once('_')
        .map(|(_, tail)| tail.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or(stem);
    Some(derived.to_string())
}

#[cfg(any(test, target_os = "macos", target_os = "linux"))]
pub(crate) fn resolve_omp_session_for_tty_key(
    home: &std::path::Path,
    tty_key: &str,
) -> Option<(String, std::path::PathBuf)> {
    let key = tty_key.trim();
    if key.is_empty() || key.contains('/') || key.contains('\\') || key.contains("..") {
        return None;
    }
    let breadcrumb = home
        .join(".omp")
        .join("agent")
        .join("terminal-sessions")
        .join(key);
    let raw = std::fs::read_to_string(&breadcrumb).ok()?;
    let sess_line = raw.lines().nth(1)?.trim();
    if !sess_line.ends_with(".jsonl") {
        return None;
    }
    let home_str = home.to_string_lossy();
    let expanded = expand_tilde_with_home(sess_line, Some(home_str.as_ref()));
    let path = std::path::PathBuf::from(expanded);
    let sid = omp_session_id_from_path(&path)?;
    Some((sid, path))
}

/// Deterministic local lookup of Oh My Pi (`omp`) exact session via controlling TTY breadcrumb
/// `~/.omp/agent/terminal-sessions/<tty_key>` for the given live `pane_pids`.
/// Returns `(session_id, session_jsonl_path)` even for brand-new `fresh` sessions whose `.jsonl`
/// does not exist on disk yet.
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub fn resolve_local_omp_session_for_pids(
    home: &std::path::Path,
    pane_pids: &[i32],
) -> Option<(String, std::path::PathBuf)> {
    for &pid in pane_pids {
        if pid <= 0 {
            continue;
        }
        let mut tty_key: Option<String> = None;

        #[cfg(target_os = "linux")]
        {
            for fd in ["0", "1", "2"] {
                let fd_path = format!("/proc/{pid}/fd/{fd}");
                if let Ok(target) = std::fs::read_link(&fd_path) {
                    let s = target.to_string_lossy();
                    if let Some(rest) = s.strip_prefix("/dev/") {
                        if rest != "null" && !rest.is_empty() {
                            tty_key = Some(rest.replace('/', "-"));
                            break;
                        }
                    }
                }
            }
        }

        if tty_key.is_none() {
            if let Ok(out) = std::process::Command::new("ps")
                .args(["-o", "tty=", "-p", &pid.to_string()])
                .output()
            {
                if out.status.success() {
                    let raw = String::from_utf8_lossy(&out.stdout);
                    let trimmed = raw.trim();
                    if !trimmed.is_empty() && trimmed != "?" && trimmed != "??" {
                        let stripped = trimmed.strip_prefix("/dev/").unwrap_or(trimmed);
                        if !stripped.is_empty() {
                            tty_key = Some(stripped.replace('/', "-"));
                        }
                    }
                }
            }
        }

        if let Some(ref key) = tty_key {
            if let Some(found) = resolve_omp_session_for_tty_key(home, key) {
                return Some(found);
            }
        }
    }
    None
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub fn resolve_local_omp_session_for_pids(
    _home: &std::path::Path,
    _pane_pids: &[i32],
) -> Option<(String, std::path::PathBuf)> {
    None
}

fn parse_discovery_json_payload(trimmed: &str) -> Result<SessionDiscoveryResult> {
    if trimmed.is_empty() {
        return Ok(SessionDiscoveryResult::default());
    }
    if trimmed.starts_with('{') {
        serde_json::from_str::<SessionDiscoveryResult>(trimmed).with_context(|| {
            let preview: String = trimmed.chars().take(200).collect();
            format!("Failed to parse discovered sessions object JSON: {preview}")
        })
    } else {
        let candidates: Vec<AgentSessionCandidate> =
            serde_json::from_str(trimmed).with_context(|| {
                let preview: String = trimmed.chars().take(200).collect();
                format!("Failed to parse discovered sessions JSON: {preview}")
            })?;
        Ok(SessionDiscoveryResult {
            candidates,
            exact_session_id: None,
        })
    }
}

/// Discover Claude Code, Codex, and Antigravity (`agy`) transcript sessions on `host_id`,
/// disambiguating multiple concurrent sessions in the same directory using exact PID mapping,
/// exact CWD, pane title, and live terminal screen fingerprints.
pub async fn discover_host_sessions(
    backend: &Arc<Backend>,
    host_id: &str,
    cwd: Option<&str>,
    agent_hint: AgentKind,
    pane_title: Option<&str>,
    screen_fingerprints: &[String],
) -> Result<Vec<AgentSessionCandidate>> {
    Ok(discover_host_sessions_for_pane(
        backend,
        host_id,
        cwd,
        agent_hint,
        pane_title,
        screen_fingerprints,
        &[],
    )
    .await?
    .candidates)
}

/// Pane-aware session discovery returning both ranked candidates and any deterministic
/// OS-level `exact_session_id` resolved from `pane_pids`.
///
/// Transport dispatch:
/// - **Local desktop (macOS / Windows / Linux):** Pure-Rust `std::fs` scan (zero shell or Python dependency).
/// - **Direct Rex WebSocket (`ws://` / `wss://` / `http(s)://`, e.g. Tailscale):** Native Rex rev-13 `list_dir` + `download_begin` (zero SSH).
/// - **Remote Windows (`RemoteOs::Windows`):** PowerShell `-EncodedCommand` over SSH / `herdr-core`.
/// - **Remote POSIX (Linux / macOS):** `sh` + `python3`/`python` over SSH / `herdr-core` (with Rex WebSocket fallback).
pub async fn discover_host_sessions_for_pane(
    backend: &Arc<Backend>,
    host_id: &str,
    cwd: Option<&str>,
    agent_hint: AgentKind,
    pane_title: Option<&str>,
    screen_fingerprints: &[String],
    pane_pids: &[i32],
) -> Result<SessionDiscoveryResult> {
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    if backend.is_local_host(host_id) {
        let cwd_owned = cwd.map(String::from);
        let title_owned = pane_title.map(String::from);
        let fps = screen_fingerprints.to_vec();
        let pids = pane_pids.to_vec();
        return tokio::task::spawn_blocking(move || {
            let Some(home) = dirs::home_dir() else {
                return Ok(SessionDiscoveryResult::default());
            };
            Ok(discover_local_sessions_in_home_with_pids(
                &home,
                cwd_owned.as_deref(),
                agent_hint,
                title_owned.as_deref(),
                &fps,
                &pids,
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
            pane_pids,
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
            pane_pids,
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
                        pane_pids,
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
    let pids_json = serde_json::to_string(pane_pids).unwrap_or_else(|_| "[]".to_string());
    let shell_res = backend
        .exec_host_shell(
            host_id,
            DISCOVER_SESSIONS_SH,
            &[cwd_arg, hint_arg, title_arg, &fp_json, &pids_json],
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
                    pane_pids,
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
                pane_pids,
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
                pane_pids,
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
            pane_pids,
        )
        .await
        {
            return Ok(win);
        }
        return Err(anyhow!("Session discovery failed on host (exit {code})"));
    }
    let text = String::from_utf8_lossy(&stdout);
    parse_discovery_json_payload(text.trim())
}

#[derive(Deserialize)]
struct TailResponse {
    file_bytes: u64,
    #[serde(default)]
    start_offset: Option<u64>,
    #[serde(default)]
    reset: bool,
    #[serde(default)]
    data_b64: String,
}

#[derive(Deserialize)]
struct RangeResponse {
    start_offset: u64,
    end_offset: u64,
    file_bytes: u64,
    #[serde(default)]
    reset: bool,
    #[serde(default)]
    data_b64: String,
}

#[derive(Clone, Debug)]
pub(crate) struct TailReadResult {
    pub(crate) file_bytes: u64,
    pub(crate) start_offset: u64,
    pub(crate) reset: bool,
    pub(crate) chunk: String,
}

#[derive(Clone, Debug)]
pub(crate) struct RangeReadResult {
    pub(crate) start_offset: u64,
    pub(crate) end_offset: u64,
    pub(crate) file_bytes: u64,
    pub(crate) reset: bool,
    pub(crate) chunk: String,
}

/// Parse virtual OpenCode SQLite session paths (`opencode://<db_path>#<session_id>`).
pub(crate) fn parse_opencode_virtual_path(path: &str) -> Option<(&str, &str)> {
    let rest = path.strip_prefix("opencode://")?;
    let (db_path, session_id) = rest.rsplit_once('#')?;
    if db_path.trim().is_empty() || session_id.trim().is_empty() {
        return None;
    }
    Some((db_path, session_id))
}

/// Parse virtual Hermes Agent SQLite session paths (`hermes://<db_path>#<session_id>`).
pub(crate) fn parse_hermes_virtual_path(path: &str) -> Option<(&str, &str)> {
    let rest = path.strip_prefix("hermes://")?;
    let (db_path, session_id) = rest.rsplit_once('#')?;
    if db_path.trim().is_empty() || session_id.trim().is_empty() {
        return None;
    }
    Some((db_path, session_id))
}

async fn tail_transcript_bytes(
    backend: &Arc<Backend>,
    host_id: &str,
    session_path: &str,
    prev_offset: u64,
    target_init_bytes: usize,
) -> Result<TailReadResult> {
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    let local_result = if backend.is_local_host(host_id) {
        let path_owned = session_path.to_string();
        let max_chunk = target_init_bytes.max(MAX_LOCAL_INITIAL_BYTES);
        Some(
            tokio::task::spawn_blocking(move || {
                tail_local_file(&path_owned, prev_offset, target_init_bytes, max_chunk)
            })
            .await
            .map_err(|e| anyhow!("Local transcript tail task failed: {e}"))??,
        )
    } else {
        None
    };
    #[cfg(any(target_os = "ios", target_os = "android"))]
    let local_result: Option<TailReadResult> = None;

    if let Some(res) = local_result {
        return Ok(res);
    }
    if let Some((base_url, sid, bid, true)) = backend.rex_fs_anchor(host_id) {
        return tail_rex_ws_file(
            &backend.rex_fs,
            host_id,
            &base_url,
            &sid,
            &bid,
            session_path,
            prev_offset,
            target_init_bytes,
        )
        .await;
    }
    let max_chunk = target_init_bytes.max(MAX_CHUNK_BYTES);
    if backend.host_remote_os(host_id) == crate::shells::RemoteOs::Windows
        || looks_like_windows_path(session_path)
    {
        match tail_remote_windows_file(
            backend,
            host_id,
            session_path,
            prev_offset,
            target_init_bytes,
            max_chunk,
        )
        .await
        {
            Ok(v) => Ok(v),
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
                        target_init_bytes,
                    )
                    .await
                } else {
                    Err(err)
                }
            }
        }
    } else {
        let offset_str = prev_offset.to_string();
        let max_init_str = target_init_bytes.to_string();
        let max_chunk_str = max_chunk.to_string();

        let shell_res = backend
            .exec_host_shell(
                host_id,
                TAIL_TRANSCRIPT_SH,
                &[session_path, &offset_str, &max_init_str, &max_chunk_str],
                12,
                max_chunk * 2,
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
                let start_offset = resp.start_offset.unwrap_or_else(|| {
                    if resp.reset || prev_offset == 0 {
                        resp.file_bytes.saturating_sub(chunk.len() as u64)
                    } else {
                        prev_offset
                    }
                });
                Ok(TailReadResult {
                    file_bytes: resp.file_bytes,
                    start_offset,
                    reset: resp.reset,
                    chunk,
                })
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
                        target_init_bytes,
                    )
                    .await
                } else {
                    match other {
                        Ok((code, _)) => Err(anyhow!(
                            "Transcript read failed (exit {code}) for {session_path}"
                        )),
                        Err(e) => Err(e),
                    }
                }
            }
        }
    }
}

/// Read an earlier byte slice `[new_start, end_offset)` before the currently buffered region
/// without re-reading or re-transferring already-loaded tail bytes. Returns `Ok(None)` when the
/// transport (Rex WebSocket-only) does not support arbitrary byte-range reads.
async fn read_earlier_transcript_range(
    backend: &Arc<Backend>,
    host_id: &str,
    session_path: &str,
    end_offset: u64,
    chunk_bytes: usize,
) -> Result<Option<RangeReadResult>> {
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    if backend.is_local_host(host_id) {
        let path_owned = session_path.to_string();
        let res = tokio::task::spawn_blocking(move || {
            read_local_byte_range(&path_owned, end_offset, chunk_bytes)
        })
        .await
        .map_err(|e| anyhow!("Local transcript range read failed: {e}"))??;
        return Ok(Some(res));
    }

    if let Some((_, _, _, true)) = backend.rex_fs_anchor(host_id) {
        return Ok(None);
    }

    if backend.host_remote_os(host_id) == crate::shells::RemoteOs::Windows
        || looks_like_windows_path(session_path)
    {
        match read_remote_windows_byte_range(
            backend,
            host_id,
            session_path,
            end_offset,
            chunk_bytes,
        )
        .await
        {
            Ok(res) => Ok(Some(res)),
            Err(err) => {
                if backend.rex_fs_anchor(host_id).is_some() {
                    Ok(None)
                } else {
                    Err(err)
                }
            }
        }
    } else {
        let end_str = end_offset.to_string();
        let chunk_str = chunk_bytes.to_string();
        let giant_str = BACKWARD_GIANT_LINE_CAP.to_string();
        let max_out = BACKWARD_GIANT_LINE_CAP.max(chunk_bytes) * 2;

        let shell_res = backend
            .exec_host_shell(
                host_id,
                READ_RANGE_TRANSCRIPT_SH,
                &[session_path, &end_str, &chunk_str, &giant_str],
                12,
                max_out,
            )
            .await;
        match shell_res {
            Ok((0, stdout)) => {
                let resp: RangeResponse = serde_json::from_slice(&stdout)
                    .context("Failed to decode transcript range response")?;
                let chunk = if resp.data_b64.is_empty() {
                    String::new()
                } else {
                    let bytes = base64::engine::general_purpose::STANDARD
                        .decode(resp.data_b64.trim())
                        .context("Failed to decode base64 transcript range chunk")?;
                    String::from_utf8_lossy(&bytes).into_owned()
                };
                Ok(Some(RangeReadResult {
                    start_offset: resp.start_offset,
                    end_offset: resp.end_offset,
                    file_bytes: resp.file_bytes,
                    reset: resp.reset,
                    chunk,
                }))
            }
            other => {
                if backend.rex_fs_anchor(host_id).is_some() {
                    Ok(None)
                } else {
                    match other {
                        Ok((code, _)) => Err(anyhow!(
                            "Transcript range read failed (exit {code}) for {session_path}"
                        )),
                        Err(e) => Err(e),
                    }
                }
            }
        }
    }
}

/// Incrementally tail `session_path` on `host_id` and parse into a normalized conversation snapshot.
#[allow(clippy::too_many_arguments)]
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
    fetch_transcript_snapshot_with_options(
        backend,
        cache,
        host_id,
        session_id,
        session_path,
        agent,
        fallback_title,
        is_working,
        force_reload,
        false,
    )
    .await
}

/// Incrementally tail `session_path` on `host_id` with optional `load_earlier` history expansion.
/// Initial loads use a fast 512 KB tail window for instant rendering (auto-expanding to 4 MB if
/// the trailing 512 KB has no complete turns), and `load_earlier = true` expands the window
/// asynchronously by +4 MB (local) / +2 MB (remote) up to the platform cap.
#[allow(clippy::too_many_arguments)]
pub async fn fetch_transcript_snapshot_with_options(
    backend: &Arc<Backend>,
    cache: &TranscriptTailCache,
    host_id: &str,
    session_id: &str,
    session_path: &str,
    agent: AgentKind,
    fallback_title: &str,
    is_working: bool,
    force_reload: bool,
    load_earlier: bool,
) -> Result<AgentConversationSnapshot> {
    if let Some((db_path, oc_sid)) = parse_opencode_virtual_path(session_path) {
        let jsonl = fetch_opencode_session_jsonl(backend, host_id, db_path, oc_sid).await?;
        let eff_sid = if session_id.is_empty() { oc_sid } else { session_id };
        return cache
            .parse_virtual_jsonl_cached(
                host_id,
                session_path,
                AgentKind::OpenCode,
                eff_sid,
                fallback_title,
                jsonl,
                is_working,
                force_reload || load_earlier,
            )
            .await;
    }

    if let Some((db_path, hm_sid)) = parse_hermes_virtual_path(session_path) {
        let jsonl = fetch_hermes_session_jsonl(backend, host_id, db_path, hm_sid).await?;
        let eff_sid = if session_id.is_empty() { hm_sid } else { session_id };
        return cache
            .parse_virtual_jsonl_cached(
                host_id,
                session_path,
                AgentKind::Hermes,
                eff_sid,
                fallback_title,
                jsonl,
                is_working,
                force_reload || load_earlier,
            )
            .await;
    }

    let is_local = {
        #[cfg(not(any(target_os = "ios", target_os = "android")))]
        {
            backend.is_local_host(host_id)
        }
        #[cfg(any(target_os = "ios", target_os = "android"))]
        {
            false
        }
    };
    let max_buffer_cap = if is_local {
        MAX_CACHED_BUFFER_BYTES_LOCAL
    } else {
        MAX_CACHED_BUFFER_BYTES_REMOTE
    };
    let backward_step = if is_local {
        BACKWARD_CHUNK_BYTES_LOCAL
    } else {
        BACKWARD_CHUNK_BYTES_REMOTE
    };
    let rex_fallback_cap = if is_local {
        MAX_LOCAL_INITIAL_BYTES
    } else {
        MAX_CACHED_BUFFER_BYTES_REMOTE
    };

    let key = (host_id.to_string(), session_path.to_string());
    if load_earlier {
        let (cur_start, cur_end, cur_buf_len, cur_win, prev_turn_count) = cache
            .entries
            .lock()
            .ok()
            .and_then(|g| {
                g.get(&key).map(|c| {
                    (
                        c.buffer_start_offset,
                        c.byte_offset,
                        c.buffer.len(),
                        c.window_bytes,
                        c.parsed
                            .as_ref()
                            .map(|p| p.snapshot.turns.len())
                            .unwrap_or(0),
                    )
                })
            })
            .unwrap_or((0, 0, 0, FAST_INITIAL_BYTES, 0));

        // Already at byte 0 of file -> perform a light incremental tail to keep bottom fresh.
        if cur_end > 0 && cur_start == 0 {
            let tail = tail_transcript_bytes(
                backend,
                host_id,
                session_path,
                cur_end,
                cur_win.max(FAST_INITIAL_BYTES),
            )
            .await?;
            return cache
                .apply_tail_and_parse(
                    host_id,
                    session_id,
                    session_path,
                    agent,
                    fallback_title,
                    is_working,
                    cur_end,
                    tail,
                    cur_win.max(FAST_INITIAL_BYTES),
                    max_buffer_cap,
                )
                .await;
        }

        // True incremental backward byte-range paging: fetch ONLY [new_start, old_start).
        if cur_end > 0 && cur_start > 0 && cur_buf_len < max_buffer_cap {
            let mut next_end = cur_start;
            let mut last_snap: Option<AgentConversationSnapshot> = None;
            let mut fell_back = false;

            // At most 2 range chunks per request in case chunk 1 landed inside a single giant turn's
            // tool outputs and produced 0 newly visible turns while earlier bytes still exist.
            for _ in 0..2 {
                match read_earlier_transcript_range(
                    backend,
                    host_id,
                    session_path,
                    next_end,
                    backward_step,
                )
                .await?
                {
                    Some(range) if !range.reset => {
                        let next_start = range.start_offset;
                        let snap = cache
                            .apply_prepend_and_parse(
                                host_id,
                                session_id,
                                session_path,
                                agent,
                                fallback_title,
                                is_working,
                                range,
                                max_buffer_cap,
                            )
                            .await?;
                        let grew_turns = snap.turns.len() > prev_turn_count;
                        let more_left = snap.has_earlier_history && next_start > 0 && next_start < next_end;
                        last_snap = Some(snap);
                        next_end = next_start;
                        if grew_turns || !more_left {
                            break;
                        }
                    }
                    _ => {
                        fell_back = true;
                        break;
                    }
                }
            }

            if !fell_back {
                if let Some(snap) = last_snap {
                    return Ok(snap);
                }
            }
        }

        // Fallback (Rex WebSocket-only transport, uncached entry, or rotated file): widen tail window.
        let next_win = cur_win
            .max(FAST_INITIAL_BYTES)
            .saturating_add(EXPAND_HISTORY_STEP_REMOTE)
            .min(rex_fallback_cap);
        let mut tail = tail_transcript_bytes(backend, host_id, session_path, 0, next_win).await?;
        tail.reset = true;
        return cache
            .apply_tail_and_parse(
                host_id,
                session_id,
                session_path,
                agent,
                fallback_title,
                is_working,
                0,
                tail,
                next_win,
                max_buffer_cap,
            )
            .await;
    }

    let (prev_offset, target_init_bytes) = if force_reload {
        cache.reset_path(host_id, session_path);
        (0, FAST_INITIAL_BYTES)
    } else {
        let (off, win) = cache
            .entries
            .lock()
            .ok()
            .and_then(|g| g.get(&key).map(|c| (c.byte_offset, c.window_bytes)))
            .unwrap_or((0, 0));
        (off, if win > 0 { win } else { FAST_INITIAL_BYTES })
    };

    let tail =
        tail_transcript_bytes(backend, host_id, session_path, prev_offset, target_init_bytes)
            .await?;

    let snap = cache
        .apply_tail_and_parse(
            host_id,
            session_id,
            session_path,
            agent,
            fallback_title,
            is_working,
            prev_offset,
            tail,
            target_init_bytes,
            max_buffer_cap,
        )
        .await?;

    // Safety net: if a 512 KB fast tail landed inside a single giant trailing tool output
    // leaving 0 complete user turns, automatically widen once to MAX_INITIAL_BYTES (4 MB).
    let needs_wider_fallback = prev_offset == 0
        && target_init_bytes < MAX_INITIAL_BYTES
        && snap.has_earlier_history
        && (snap.turns.is_empty()
            || (snap.turns.len() == 1 && snap.turns[0].user_text.trim().is_empty()));
    if needs_wider_fallback {
        let wider = MAX_INITIAL_BYTES.min(max_buffer_cap);
        let mut tail2 = tail_transcript_bytes(backend, host_id, session_path, 0, wider).await?;
        tail2.reset = true;
        return cache
            .apply_tail_and_parse(
                host_id,
                session_id,
                session_path,
                agent,
                fallback_title,
                is_working,
                0,
                tail2,
                wider,
                max_buffer_cap,
            )
            .await;
    }

    Ok(snap)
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
/// Args: `$1 = cwd`, `$2 = agent_hint` (`claude` | `codex` | `agy` | `""`), `$3 = pane_title`, `$4 = screen_fingerprints_json`, `$5 = pane_pids_json`.
pub(crate) const DISCOVER_SESSIONS_SH: &str = r##"
PY="$(command -v python3 || command -v python)"
[ -n "$PY" ] || exit 127
"$PY" - "$1" "$2" "$3" "$4" "${5:-[]}" <<'PYEOF'
import glob, json, os, sqlite3, subprocess, sys
from urllib.parse import unquote

cwd_in = (sys.argv[1] or "").strip() if len(sys.argv) > 1 else ""
hint = (sys.argv[2] or "").strip().lower() if len(sys.argv) > 2 else ""
pane_title_in = (sys.argv[3] or "").strip() if len(sys.argv) > 3 else ""
fp_raw = (sys.argv[4] or "[]").strip() if len(sys.argv) > 4 else "[]"
pids_raw = (sys.argv[5] or "[]").strip() if len(sys.argv) > 5 else "[]"
try:
    fingerprints = [
        " ".join(str(x).split()).lower()
        for x in json.loads(fp_raw)
        if isinstance(x, str) and len(x.strip()) >= 4
    ][:12]
except Exception:
    fingerprints = []
try:
    pane_pids = [int(p) for p in json.loads(pids_raw) if isinstance(p, (int, float)) and int(p) > 0][:8]
except Exception:
    pane_pids = []

home = os.path.expanduser("~")

exact_session_id = None
exact_session_cwd = ""
if pane_pids and (not hint or hint == "claude"):
    for pid in pane_pids:
        sp = os.path.join(home, ".claude", "sessions", f"{pid}.json")
        if os.path.isfile(sp):
            try:
                with open(sp, "r", encoding="utf-8", errors="replace") as sfh:
                    so = json.load(sfh)
                sid = str(so.get("sessionId") or "").strip()
                if sid:
                    exact_session_id = sid
                    exact_session_cwd = str(so.get("cwd") or "").strip()
                    break
            except Exception:
                pass

if not exact_session_id and pane_pids and (not hint or hint == "agy"):
    def _extract_agy_lock(p):
        if "antigravity" in p and "/presence/" in p and p.endswith(".lock"):
            base = os.path.basename(p)[:-5]
            if base and "/" not in base:
                return base
        return None
    for pid in pane_pids:
        fddir = f"/proc/{pid}/fd"
        if os.path.isdir(fddir):
            try:
                for fn in os.listdir(fddir):
                    try:
                        tgt = os.readlink(os.path.join(fddir, fn))
                        cid = _extract_agy_lock(tgt)
                        if cid:
                            exact_session_id = cid
                            break
                    except Exception:
                        pass
            except Exception:
                pass
        if exact_session_id:
            break
    if not exact_session_id:
        try:
            pid_csv = ",".join(str(p) for p in pane_pids[:8])
            lsof_bin = (
                "/usr/sbin/lsof"
                if os.path.isfile("/usr/sbin/lsof")
                else ("/usr/bin/lsof" if os.path.isfile("/usr/bin/lsof") else "lsof")
            )
            proc = subprocess.run(
                [lsof_bin, "-nP", "-Fn", "-p", pid_csv],
                stdout=subprocess.PIPE,
                stderr=subprocess.DEVNULL,
                timeout=4.0,
            )
            out = (proc.stdout or b"").decode("utf-8", errors="replace")
            for ln in out.splitlines():
                if ln.startswith("n"):
                    cid = _extract_agy_lock(ln[1:])
                    if cid:
                        exact_session_id = cid
                        break
        except Exception:
            pass

exact_omp_path = ""
if not exact_session_id and pane_pids and (not hint or hint == "omp"):
    def _pid_tty_key(pid):
        for fd in ("0", "1", "2"):
            fdp = f"/proc/{pid}/fd/{fd}"
            if os.path.islink(fdp):
                try:
                    tgt = os.readlink(fdp)
                    if tgt.startswith("/dev/") and tgt != "/dev/null":
                        return tgt[5:].replace("/", "-")
                except Exception:
                    pass
        try:
            out = subprocess.check_output(
                ["ps", "-o", "tty=", "-p", str(pid)],
                stderr=subprocess.DEVNULL,
                timeout=1.0,
            ).decode("utf-8", errors="replace").strip()
            if out and out not in ("?", "??"):
                if out.startswith("/dev/"):
                    out = out[5:]
                return out.replace("/", "-")
        except Exception:
            pass
        return None

    def _omp_sid_from_path(p):
        if os.path.isfile(p):
            try:
                with open(p, "r", encoding="utf-8", errors="replace") as fh:
                    for i, ln in enumerate(fh):
                        if i > 40:
                            break
                        ln = ln.strip()
                        if ln.startswith("{"):
                            o = json.loads(ln)
                            if o.get("type") == "session" and isinstance(o.get("id"), str) and o["id"].strip():
                                return o["id"].strip()
            except Exception:
                pass
        stem = os.path.splitext(os.path.basename(p))[0]
        if "_" in stem:
            tail = stem.rsplit("_", 1)[1].strip()
            if tail:
                return tail
        return stem or None

    for pid in pane_pids:
        tkey = _pid_tty_key(pid)
        if not tkey:
            continue
        tf = os.path.join(home, ".omp", "agent", "terminal-sessions", tkey)
        if not os.path.isfile(tf):
            continue
        try:
            with open(tf, "r", encoding="utf-8", errors="replace") as fh:
                tlines = [ln.strip() for ln in fh.readlines()[:4]]
            if len(tlines) >= 2 and tlines[1].endswith(".jsonl"):
                ep = os.path.expanduser(tlines[1])
                sid = _omp_sid_from_path(ep)
                if sid:
                    exact_session_id = sid
                    exact_omp_path = os.path.normpath(ep)
                    break
        except Exception:
            pass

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
    ls = s.lstrip()
    if ls.startswith(("<task-notification>", "<local-command-", "<command-name>", "<system-reminder>", "<teammate-message")):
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

def extract_tail_plain_text(path, max_bytes=163840):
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
                    if 4 <= len(cur) <= 32000:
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

_sqlite_ro_conns = {}
_sqlite_tables_cache = {}

def _get_sqlite_ro_conn(db_path):
    if db_path in _sqlite_ro_conns:
        return _sqlite_ro_conns[db_path]
    try:
        con = sqlite3.connect(f"file:{db_path}?mode=ro", uri=True, timeout=1.5)
        _sqlite_ro_conns[db_path] = con
        _sqlite_tables_cache[db_path] = {
            r[0] for r in con.execute("SELECT name FROM sqlite_master WHERE type='table'").fetchall()
        }
        return con
    except Exception:
        _sqlite_ro_conns[db_path] = None
        return None

def _collect_json_strings(obj, chunks):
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

def extract_opencode_tail_text(vpath):
    try:
        rest = vpath[len("opencode://"):]
        db_path, sid = rest.rsplit("#", 1)
        con = _get_sqlite_ro_conn(db_path)
        if con is None:
            return ""
        tables = _sqlite_tables_cache.get(db_path, set())
        chunks = []
        for tbl in ("session_part", "part"):
            if tbl not in tables:
                continue
            rows = con.execute(
                f"SELECT data FROM {tbl} WHERE session_id=? ORDER BY time_created DESC LIMIT 30",
                (sid,),
            ).fetchall()
            for (raw,) in rows:
                if not isinstance(raw, str) or not raw.strip():
                    continue
                try:
                    _collect_json_strings(json.loads(raw), chunks)
                except Exception:
                    if len(raw) >= 4:
                        chunks.append(raw)
            if chunks:
                break
        return " ".join(" ".join(chunks).split()).lower()
    except Exception:
        return ""

def extract_hermes_tail_text(vpath):
    try:
        rest = vpath[len("hermes://"):]
        db_path, sid = rest.rsplit("#", 1)
        con = _get_sqlite_ro_conn(db_path)
        if con is None:
            return ""
        tables = _sqlite_tables_cache.get(db_path, set())
        if "messages" not in tables:
            return ""
        mcols = {r[1] for r in con.execute("PRAGMA table_info(messages)").fetchall()}
        where_active = "AND active = 1" if "active" in mcols else ""
        rows = con.execute(
            f"SELECT COALESCE(content, '') FROM messages "
            f"WHERE session_id=? AND role IN ('user', 'assistant') {where_active} "
            f"ORDER BY id DESC LIMIT 24",
            (sid,),
        ).fetchall()
        chunks = [c for (c,) in rows if isinstance(c, str) and c.strip()]
        return " ".join(" ".join(chunks).split()).lower()
    except Exception:
        return ""

results = []
seen_paths = set()

# 1. Claude Code (~/.claude/projects/*/*.jsonl)
if not hint or hint == "claude":
    cfiles_all = glob.glob(os.path.join(home, ".claude", "projects", "*", "*.jsonl"))
    cfiles_all.sort(key=lambda p: os.path.getmtime(p) if os.path.exists(p) else 0, reverse=True)
    priority_cfiles = []
    if exact_session_id:
        for p in cfiles_all:
            if os.path.splitext(os.path.basename(p))[0] == exact_session_id:
                priority_cfiles.append(p)
                break
    if target_cwd:
        enc_cwd = target_cwd.replace("/", "-").replace("_", "-").replace(".", "-")
        enc_alt = target_cwd.replace("/", "-")
        for slug in (enc_cwd, enc_alt):
            sdir = os.path.join(home, ".claude", "projects", slug)
            if os.path.isdir(sdir):
                sfiles = glob.glob(os.path.join(sdir, "*.jsonl"))
                sfiles.sort(key=lambda p: os.path.getmtime(p) if os.path.exists(p) else 0, reverse=True)
                priority_cfiles.extend(sfiles[:20])
    cfiles = []
    cseen = set()
    for p in priority_cfiles + cfiles_all[:40]:
        if p not in cseen:
            cseen.add(p)
            cfiles.append(p)
    for f in cfiles:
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

    def pick_agy_transcript(logs_dir):
        fp = os.path.join(logs_dir, "transcript_full.jsonl")
        try:
            if os.path.isfile(fp) and os.path.getsize(fp) > 0:
                return fp
        except Exception:
            pass
        cp = os.path.join(logs_dir, "transcript.jsonl")
        try:
            if os.path.isfile(cp) and os.path.getsize(cp) > 0:
                return cp
        except Exception:
            pass
        return None

    afiles = []
    seen_agy_dirs = set()
    for root in agy_roots:
        for logs_dir in glob.glob(os.path.join(root, "brain", "*", ".system_generated", "logs")):
            if logs_dir in seen_agy_dirs:
                continue
            seen_agy_dirs.add(logs_dir)
            picked = pick_agy_transcript(logs_dir)
            if picked:
                afiles.append(picked)
    afiles.sort(key=lambda p: os.path.getmtime(p) if os.path.exists(p) else 0, reverse=True)
    if exact_session_id:
        for root in agy_roots:
            ep = pick_agy_transcript(os.path.join(root, "brain", exact_session_id, ".system_generated", "logs"))
            if ep:
                afiles = [ep] + [p for p in afiles if p != ep]
                break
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

# 4. Oh My Pi (`omp`) & Pi (`pi-coding-agent`) JSONL sessions
pi_family_specs = []
if not hint or hint == "omp":
    pi_family_specs.append(("omp", "Oh My Pi", [os.path.join(home, ".omp", "agent", "sessions")]))
if not hint or hint == "pi":
    pi_roots = [os.path.join(home, ".pi", "agent", "sessions")]
    env_sess = os.environ.get("PI_CODING_AGENT_SESSION_DIR", "").strip()
    env_dir = os.environ.get("PI_CODING_AGENT_DIR", "").strip()
    if env_sess:
        pi_roots.insert(0, env_sess)
    if env_dir:
        pi_roots.insert(0, os.path.join(env_dir, "sessions"))
    pi_family_specs.append(("pi", "Pi", pi_roots))

# Optional boost from ~/.omp/agent/terminal-sessions/* (line 1 = cwd, line 2 = active jsonl path)
omp_tty_active = set()
if not hint or hint == "omp":
    for tf in glob.glob(os.path.join(home, ".omp", "agent", "terminal-sessions", "*")):
        try:
            with open(tf, "r", encoding="utf-8", errors="replace") as fh:
                lines = [ln.strip() for ln in fh.readlines()[:3]]
            if len(lines) >= 2 and lines[1].endswith(".jsonl") and os.path.isfile(lines[1]):
                if not target_cwd or cwd_match_rank(lines[0]) > 0:
                    omp_tty_active.add(os.path.normpath(lines[1]))
        except Exception:
            pass

for agent_key, default_title, roots in pi_family_specs:
    pfiles = []
    for root in roots:
        if not os.path.isdir(root):
            continue
        pfiles.extend(glob.glob(os.path.join(root, "*", "*.jsonl")))
        pfiles.extend(glob.glob(os.path.join(root, "*.jsonl")))
    # Deduplicate and skip hidden lock/temp files
    pfiles = [p for p in dict.fromkeys(pfiles) if not os.path.basename(p).startswith(".")]
    pfiles.sort(key=lambda p: os.path.getmtime(p) if os.path.exists(p) else 0, reverse=True)
    if agent_key == "omp" and exact_omp_path and os.path.isfile(exact_omp_path):
        pfiles = [exact_omp_path] + [p for p in pfiles if os.path.normpath(p) != exact_omp_path]
    for f in pfiles[:40]:
        if f in seen_paths:
            continue
        try:
            st = os.stat(f)
            if st.st_size == 0:
                continue
            title = ""
            fcwd = ""
            sid = os.path.splitext(os.path.basename(f))[0]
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
                    t = o.get("type")
                    if t == "session":
                        if not fcwd and isinstance(o.get("cwd"), str) and o["cwd"]:
                            fcwd = o["cwd"]
                        if isinstance(o.get("id"), str) and o["id"]:
                            sid = o["id"]
                    elif t in ("title", "title_change") and isinstance(o.get("title"), str) and o["title"].strip():
                        title = clean_title(o["title"])
                    elif t == "session_info":
                        nm = o.get("name") or o.get("title") or ""
                        if isinstance(nm, str) and nm.strip():
                            title = clean_title(nm)
                    elif t == "message" and not title:
                        msg = o.get("message") if isinstance(o.get("message"), dict) else {}
                        if msg.get("role") == "user":
                            c = msg.get("content")
                            if isinstance(c, str):
                                title = clean_title(c)
                            elif isinstance(c, list):
                                for b in c:
                                    if isinstance(b, dict) and b.get("type") == "text":
                                        title = clean_title(b.get("text", ""))
                                        if title:
                                            break
                            if not title and isinstance(msg.get("richText"), list) and msg["richText"]:
                                if isinstance(msg["richText"][0], str):
                                    title = clean_title(msg["richText"][0])
            rank = cwd_match_rank(fcwd)
            if agent_key == "omp" and exact_omp_path and os.path.normpath(f) == exact_omp_path:
                exact_session_id = sid
            seen_paths.add(f)
            results.append({
                "id": sid,
                "agent": agent_key,
                "path": f,
                "title": title or default_title,
                "cwd": fcwd or None,
                "modified_ms": int(st.st_mtime * 1000),
                "file_bytes": st.st_size,
                "cwd_match": rank > 0,
                "_cwd_rank": rank,
                "_tty_active": (agent_key == "omp" and not exact_omp_path and os.path.normpath(f) in omp_tty_active),
            })
        except Exception:
            continue

# 5. OpenCode SQLite (~/.local/share/opencode/opencode.db; supports v2 session_v2 and legacy v1 session)
if not hint or hint == "opencode":
    oc_dbs = []
    xdg_data = os.environ.get("XDG_DATA_HOME", "").strip()
    if xdg_data:
        oc_dbs.append(os.path.join(xdg_data, "opencode", "opencode.db"))
    oc_dbs.append(os.path.join(home, ".local", "share", "opencode", "opencode.db"))
    for db in dict.fromkeys(oc_dbs):
        if not os.path.isfile(db):
            continue
        try:
            con = sqlite3.connect(f"file:{db}?mode=ro", uri=True, timeout=2.0)
            cur = con.cursor()
            tables = {r[0] for r in cur.execute("SELECT name FROM sqlite_master WHERE type='table'").fetchall()}
            rows = []
            if "session_v2" in tables:
                rows = cur.execute(
                    "SELECT id, title, directory, time_updated, "
                    "COALESCE(tokens_input,0)+COALESCE(tokens_output,0) "
                    "FROM session_v2 WHERE parent_id IS NULL AND time_archived IS NULL "
                    "ORDER BY time_updated DESC LIMIT 30"
                ).fetchall()
            if not rows and "session" in tables:
                rows = cur.execute(
                    "SELECT id, title, directory, time_updated, "
                    "COALESCE(tokens_input,0)+COALESCE(tokens_output,0) "
                    "FROM session WHERE parent_id IS NULL AND time_archived IS NULL "
                    "ORDER BY time_updated DESC LIMIT 30"
                ).fetchall()
            con.close()
            for sid, stitle, sdir, tup, toks in rows:
                vpath = f"opencode://{db}#{sid}"
                if vpath in seen_paths:
                    continue
                seen_paths.add(vpath)
                rank = cwd_match_rank(sdir or "")
                results.append({
                    "id": str(sid),
                    "agent": "opencode",
                    "path": vpath,
                    "title": clean_title(stitle or "") or "OpenCode",
                    "cwd": (sdir or None),
                    "modified_ms": int(tup or 0),
                    "file_bytes": max(int(toks or 0), 1),
                    "cwd_match": rank > 0,
                    "_cwd_rank": rank,
                })
        except Exception:
            continue

# 6. Hermes Agent SQLite (~/.hermes/state.db, $HERMES_HOME/state.db, ~/.hermes/profiles/*/state.db)
if not hint or hint == "hermes":
    hm_dbs = []
    hm_home = os.environ.get("HERMES_HOME", "").strip()
    if hm_home:
        hm_dbs.append(os.path.join(os.path.expanduser(hm_home), "state.db"))
    hm_dbs.append(os.path.join(home, ".hermes", "state.db"))
    hm_dbs.extend(glob.glob(os.path.join(home, ".hermes", "profiles", "*", "state.db")))
    for db in dict.fromkeys(hm_dbs):
        if not os.path.isfile(db):
            continue
        try:
            con = sqlite3.connect(f"file:{db}?mode=ro", uri=True, timeout=2.0)
            cur = con.cursor()
            tables = {r[0] for r in cur.execute("SELECT name FROM sqlite_master WHERE type='table'").fetchall()}
            if "sessions" not in tables:
                con.close()
                continue
            cols = {r[1] for r in cur.execute("PRAGMA table_info(sessions)").fetchall()}
            sel_title = "COALESCE(title, display_name, '')" if "display_name" in cols else "COALESCE(title, '')"
            sel_cwd = "COALESCE(cwd, '')" if "cwd" in cols else "''"
            sel_mc = "COALESCE(model_config, '')" if "model_config" in cols else "''"
            sel_ts = (
                "COALESCE(last_activity_at, ended_at, started_at, 0)"
                if "last_activity_at" in cols
                else "COALESCE(ended_at, started_at, 0)"
            )
            sel_src = "COALESCE(source, '')" if "source" in cols else "''"
            sel_ended = "ended_at" if "ended_at" in cols else "NULL"
            where_arch = "WHERE COALESCE(archived, 0) = 0" if "archived" in cols else ""
            rows = cur.execute(
                f"SELECT id, {sel_title}, {sel_cwd}, {sel_mc}, {sel_ts}, "
                f"COALESCE(input_tokens,0)+COALESCE(output_tokens,0), {sel_src}, {sel_ended} "
                f"FROM sessions {where_arch} ORDER BY {sel_ts} DESC LIMIT 30"
            ).fetchall()
            con.close()
            for sid, stitle, scwd, smc, sts, toks, ssrc, sended in rows:
                vpath = f"hermes://{db}#{sid}"
                if vpath in seen_paths:
                    continue
                seen_paths.add(vpath)
                cand_cwd = (scwd or "").strip()
                if not cand_cwd and smc:
                    try:
                        mc_obj = json.loads(smc)
                        if isinstance(mc_obj, dict) and isinstance(mc_obj.get("cwd"), str):
                            cand_cwd = mc_obj["cwd"].strip()
                    except Exception:
                        pass
                ts_val = float(sts or 0)
                mod_ms = int(ts_val) if ts_val > 1e12 else int(ts_val * 1000)
                rank = cwd_match_rank(cand_cwd)
                results.append({
                    "id": str(sid),
                    "agent": "hermes",
                    "path": vpath,
                    "title": clean_title(stitle or "") or "Hermes",
                    "cwd": (cand_cwd or None),
                    "modified_ms": mod_ms,
                    "file_bytes": max(int(toks or 0), 1),
                    "cwd_match": rank > 0,
                    "_cwd_rank": rank,
                    "_tty_active": (ssrc == "cli" and sended is None),
                })
        except Exception:
            continue

# Pre-sort by (exact match, agent match, cwd_rank, mtime) so we inspect the most plausible
# 18 candidates against the pane's live terminal screen fingerprints + title.
results.sort(
    key=lambda r: (
        1 if (exact_session_id and r["id"] == exact_session_id) else 0,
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

    # Score live terminal screen fingerprint overlap on top 18 plausible candidates (JSONL + SQLite)
    hits = 0
    if fingerprints and idx < 18:
        p = r["path"]
        if p.startswith("opencode://"):
            tail_text = extract_opencode_tail_text(p)
        elif p.startswith("hermes://"):
            tail_text = extract_hermes_tail_text(p)
        else:
            tail_text = extract_tail_plain_text(p)
        if tail_text:
            for fp in fingerprints:
                if fp in tail_text:
                    hits += 1
            if hits > 0:
                score += 1500 + hits * 400
    r["fingerprint_hits"] = hits
    is_exact = bool(exact_session_id and r["id"] == exact_session_id)
    r["exact_match"] = is_exact
    if is_exact:
        score += 100000
    if r.get("_tty_active") and (hint == "hermes" or r["_cwd_rank"] > 0):
        score += 300
    r["_score"] = score

for _con in _sqlite_ro_conns.values():
    if _con is not None:
        try:
            _con.close()
        except Exception:
            pass

results.sort(key=lambda r: (r["_score"], r["modified_ms"]), reverse=True)

clean_out = []
for r in results[:15]:
    r.pop("_cwd_rank", None)
    r.pop("_score", None)
    r.pop("_tty_active", None)
    clean_out.append(r)

print(json.dumps({"exact_session_id": exact_session_id, "candidates": clean_out}, ensure_ascii=False))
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
    print(json.dumps({"file_bytes": size, "start_offset": offset, "reset": reset, "data_b64": ""}))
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

start_offset = offset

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
    "start_offset": start_offset,
    "reset": reset,
    "data_b64": base64.b64encode(usable).decode("ascii"),
}))
PYEOF
"##;

/// Backward line-aligned JSONL byte-range reader `[new_start, end_offset)` using Python 3.
/// Args: `$1 = path`, `$2 = end_offset`, `$3 = chunk_bytes`, `$4 = giant_line_cap`.
const READ_RANGE_TRANSCRIPT_SH: &str = r##"
PY="$(command -v python3 || command -v python)"
[ -n "$PY" ] || exit 127
"$PY" - "$1" "$2" "$3" "$4" <<'PYEOF'
import base64, json, os, sys

path = os.path.expanduser(sys.argv[1])
end_offset = int(sys.argv[2])
chunk_bytes = max(4096, int(sys.argv[3]))
giant_cap = max(chunk_bytes, int(sys.argv[4]))

if not os.path.isfile(path):
    sys.exit(2)

size = os.path.getsize(path)
if end_offset == 0:
    print(json.dumps({"start_offset": 0, "end_offset": 0, "file_bytes": size, "reset": False, "data_b64": ""}))
    sys.exit(0)

if end_offset > size:
    print(json.dumps({"start_offset": 0, "end_offset": end_offset, "file_bytes": size, "reset": True, "data_b64": ""}))
    sys.exit(0)

def read_slice(step):
    req_start = max(0, end_offset - step)
    to_read = end_offset - req_start
    with open(path, "rb") as fh:
        fh.seek(req_start)
        data = fh.read(to_read)
    if req_start == 0:
        return 0, data
    nl = data.find(b"\n")
    if nl != -1 and nl + 1 < len(data):
        return req_start + nl + 1, data[nl + 1:]
    return None

res = read_slice(chunk_bytes)
if res is None and giant_cap > chunk_bytes:
    res = read_slice(giant_cap)
if res is None:
    actual_start = max(0, end_offset - giant_cap)
    usable = b""
else:
    actual_start, usable = res

print(json.dumps({
    "start_offset": actual_start,
    "end_offset": end_offset,
    "file_bytes": size,
    "reset": False,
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
    if parts.len() >= 2
        && (parts[0].eq_ignore_ascii_case("users") || parts[0].eq_ignore_ascii_case("home"))
    {
        let rest = &parts[2..];
        return Some(if rest.is_empty() {
            "~".to_string()
        } else {
            format!("~/{}", rest.join("/"))
        });
    }
    if parts.len() >= 3
        && parts[0].eq_ignore_ascii_case("var")
        && parts[1].eq_ignore_ascii_case("home")
    {
        let rest = &parts[3..];
        return Some(if rest.is_empty() {
            "~".to_string()
        } else {
            format!("~/{}", rest.join("/"))
        });
    }
    if !parts.is_empty() && parts[0].eq_ignore_ascii_case("root") {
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

/// Returns `true` if two working directory paths match (exact or parent/child),
/// handling `file://` URIs, `~/` home shorthand, trailing slashes, and Windows case/separators.
pub fn paths_match_cwd(a: &str, b: &str) -> bool {
    if a.trim().is_empty() || b.trim().is_empty() {
        return false;
    }
    cwd_match_rank(Some(a), b) > 0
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

fn normalize_tail_for_fingerprints(parts: &[String]) -> String {
    parts
        .iter()
        .flat_map(|s| s.split_whitespace())
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase()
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
    normalize_tail_for_fingerprints(&pieces)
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
    let trimmed = s.trim_start();
    if trimmed.starts_with("<task-notification>")
        || trimmed.starts_with("<local-command-")
        || trimmed.starts_with("<command-name>")
        || trimmed.starts_with("<system-reminder>")
        || trimmed.starts_with("<teammate-message")
    {
        return String::new();
    }
    let line = s
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("")
        .trim();
    line.chars().take(max_chars).collect()
}

/// Pure-Rust local session discovery across Windows, Linux, and macOS (zero shell / Python dependency).
#[cfg(test)]
pub(crate) fn discover_local_sessions_in_home(
    home: &std::path::Path,
    cwd: Option<&str>,
    agent_hint: AgentKind,
    pane_title: Option<&str>,
    screen_fingerprints: &[String],
) -> Vec<AgentSessionCandidate> {
    discover_local_sessions_in_home_with_pids(
        home,
        cwd,
        agent_hint,
        pane_title,
        screen_fingerprints,
        &[],
    )
    .candidates
}

/// Pure-Rust local session discovery with optional live `pane_pids` for exact PID -> sessionId lookup.
pub(crate) fn discover_local_sessions_in_home_with_pids(
    home: &std::path::Path,
    cwd: Option<&str>,
    agent_hint: AgentKind,
    pane_title: Option<&str>,
    screen_fingerprints: &[String],
    pane_pids: &[i32],
) -> SessionDiscoveryResult {
    discover_local_sessions_in_home_inner(
        home,
        cwd,
        agent_hint,
        pane_title,
        screen_fingerprints,
        pane_pids,
        None,
    )
}

fn discover_local_sessions_in_home_inner(
    home: &std::path::Path,
    cwd: Option<&str>,
    agent_hint: AgentKind,
    pane_title: Option<&str>,
    screen_fingerprints: &[String],
    pane_pids: &[i32],
    exact_omp_override: Option<(String, std::path::PathBuf)>,
) -> SessionDiscoveryResult {
    let home_str = home.to_string_lossy();
    let target_cwd_owned = expand_tilde_with_home(cwd.unwrap_or(""), Some(home_str.as_ref()));
    let target_cwd = target_cwd_owned.as_str();
    let title_low = pane_title.unwrap_or("").trim().to_ascii_lowercase();
    let fps_low: Vec<String> = screen_fingerprints
        .iter()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| s.chars().count() >= 4)
        .take(12)
        .collect();

    struct Scored {
        cand: AgentSessionCandidate,
        cwd_rank: i32,
        score: i64,
    }
    let mut found: Vec<Scored> = Vec::new();

    let want_claude = matches!(agent_hint, AgentKind::Claude | AgentKind::Unknown);
    let want_codex = matches!(agent_hint, AgentKind::Codex | AgentKind::Unknown);
    let want_agy = matches!(agent_hint, AgentKind::Agy | AgentKind::Unknown);
    let want_omp = matches!(agent_hint, AgentKind::Omp | AgentKind::Unknown);
    let want_pi = matches!(agent_hint, AgentKind::Pi | AgentKind::Unknown);
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    let want_opencode = matches!(agent_hint, AgentKind::OpenCode | AgentKind::Unknown);
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    let want_hermes = matches!(agent_hint, AgentKind::Hermes | AgentKind::Unknown);

    // Deterministic OS-level PID / TTY -> sessionId lookup
    let mut exact_session_id: Option<String> = None;
    let mut exact_omp_path: Option<std::path::PathBuf> = None;
    if want_claude && !pane_pids.is_empty() {
        if let Some((sid, _exact_cwd)) = resolve_local_claude_session_for_pids(home, pane_pids) {
            exact_session_id = Some(sid);
        }
    }
    if exact_session_id.is_none() && want_agy && !pane_pids.is_empty() {
        if let Some(cid) = resolve_local_agy_session_for_pids(pane_pids) {
            exact_session_id = Some(cid);
        }
    }
    if exact_session_id.is_none() && want_omp {
        let resolved_omp = exact_omp_override.or_else(|| {
            if !pane_pids.is_empty() {
                resolve_local_omp_session_for_pids(home, pane_pids)
            } else {
                None
            }
        });
        if let Some((sid, path)) = resolved_omp {
            exact_session_id = Some(sid);
            exact_omp_path = Some(path);
        }
    }

    // 1. Claude Code: <home>/.claude/projects/*/*.jsonl
    let claude_root = home.join(".claude").join("projects");
    if want_claude {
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
        let target_slug = if target_cwd.is_empty() {
            String::new()
        } else {
            encode_claude_project_slug(target_cwd).to_ascii_lowercase()
        };
        let mut selected: Vec<(u64, u64, std::path::PathBuf)> = Vec::new();
        let mut seen_paths: HashSet<std::path::PathBuf> = HashSet::new();
        // Priority 1: exact PID-matched session file (even if older than global top 40)
        if let Some(ref exact_sid) = exact_session_id {
            for item in &files {
                if item.2.file_stem().and_then(|s| s.to_str()) == Some(exact_sid.as_str())
                    && seen_paths.insert(item.2.clone())
                {
                    selected.push(item.clone());
                }
            }
        }
        // Priority 2: files inside the target CWD's encoded Claude project folder
        if !target_slug.is_empty() {
            for item in &files {
                let parent_low = item
                    .2
                    .parent()
                    .and_then(|d| d.file_name())
                    .and_then(|n| n.to_str())
                    .unwrap_or("")
                    .to_ascii_lowercase();
                if parent_low == target_slug && seen_paths.insert(item.2.clone()) {
                    selected.push(item.clone());
                    if selected.len() >= 25 {
                        break;
                    }
                }
            }
        }
        // Priority 3: global top 40 most recently modified Claude files
        for item in files.into_iter().take(40) {
            if seen_paths.insert(item.2.clone()) {
                selected.push(item);
            }
        }
        for (mod_ms, bytes, p) in selected {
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
            let mut cwd_rank = cwd_match_rank(cand_cwd.as_deref(), target_cwd);
            if cwd_rank == 0 && !target_slug.is_empty() {
                let parent_low = p
                    .parent()
                    .and_then(|d| d.file_name())
                    .and_then(|n| n.to_str())
                    .unwrap_or("")
                    .to_ascii_lowercase();
                if parent_low == target_slug {
                    cwd_rank = 2;
                    if cand_cwd.is_none() {
                        cand_cwd = Some(target_cwd.to_string());
                    }
                }
            }
            let is_exact = exact_session_id.as_deref() == Some(id.as_str());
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
                    fingerprint_hits: 0,
                    exact_match: is_exact,
                },
                cwd_rank,
                score: 0,
            });
        }
    }
    }

    // 2. Codex: <home>/.codex/sessions/*/*/*/*.jsonl (recursive walk up to depth 4)
    let codex_root = home.join(".codex").join("sessions");
    if want_codex && codex_root.is_dir() {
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
                    fingerprint_hits: 0,
                    exact_match: false,
                },
                cwd_rank,
                score: 0,
            });
        }
    }

    // 3. Antigravity CLI (`agy`): <home>/.gemini/antigravity-cli/brain/*/.system_generated/logs/transcript.jsonl
    if want_agy {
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
            let logs_dir = ent.path().join(".system_generated").join("logs");
            let full_p = logs_dir.join("transcript_full.jsonl");
            let compact_p = logs_dir.join("transcript.jsonl");
            let chosen = match std::fs::metadata(&full_p) {
                Ok(meta) if meta.is_file() && meta.len() > 0 => Some((full_p, meta)),
                _ => match std::fs::metadata(&compact_p) {
                    Ok(meta) if meta.is_file() && meta.len() > 0 => Some((compact_p, meta)),
                    _ => None,
                },
            };
            if let Some((p, meta)) = chosen {
                files.push((mtime_ms(&meta), meta.len(), conv_id, p));
            }
        }
        files.sort_by(|a, b| b.0.cmp(&a.0));
        if let Some(ref exact_sid) = exact_session_id {
            if let Some(pos) = files.iter().position(|(_, _, cid, _)| cid == exact_sid) {
                let exact_entry = files.remove(pos);
                files.insert(0, exact_entry);
            }
        }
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
            let is_exact = exact_session_id.as_deref() == Some(conv_id.as_str());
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
                    fingerprint_hits: 0,
                    exact_match: is_exact,
                },
                cwd_rank,
                score: 0,
            });
        }
    }
    }

    // 4. Oh My Pi (`omp`) & Pi (`pi-coding-agent`):
    //    <home>/.omp/agent/sessions/*/*.jsonl and <home>/.pi/agent/sessions/*/*.jsonl
    let mut omp_tty_active: HashSet<String> = HashSet::new();
    if want_omp {
        let omp_tty_dir = home.join(".omp").join("agent").join("terminal-sessions");
        if let Ok(entries) = std::fs::read_dir(&omp_tty_dir) {
            for ent in entries.flatten() {
                if let Ok(content) = std::fs::read_to_string(ent.path()) {
                    let mut lines = content.lines().map(str::trim);
                    let tty_cwd = lines.next().unwrap_or("");
                    let tty_path = lines.next().unwrap_or("");
                    if tty_path.ends_with(".jsonl")
                        && (target_cwd.is_empty() || cwd_match_rank(Some(tty_cwd), target_cwd) > 0)
                    {
                        omp_tty_active.insert(normalize_path_for_compare(tty_path));
                    }
                }
            }
        }
    }

    let mut pi_family_roots: Vec<(AgentKind, &'static str, Vec<std::path::PathBuf>)> = Vec::new();
    if want_omp {
        pi_family_roots.push((
            AgentKind::Omp,
            "Oh My Pi",
            vec![home.join(".omp").join("agent").join("sessions")],
        ));
    }
    if want_pi {
        let mut pi_roots = vec![home.join(".pi").join("agent").join("sessions")];
        if let Ok(custom_sess) = std::env::var("PI_CODING_AGENT_SESSION_DIR") {
            if !custom_sess.trim().is_empty() {
                pi_roots.insert(0, std::path::PathBuf::from(custom_sess.trim()));
            }
        }
        if let Ok(custom_dir) = std::env::var("PI_CODING_AGENT_DIR") {
            if !custom_dir.trim().is_empty() {
                pi_roots.insert(0, std::path::PathBuf::from(custom_dir.trim()).join("sessions"));
            }
        }
        pi_family_roots.push((AgentKind::Pi, "Pi", pi_roots));
    }

    for (agent_kind, default_title, roots) in pi_family_roots {
        let mut files: Vec<(u64, u64, std::path::PathBuf)> = Vec::new();
        let mut seen_local: HashSet<std::path::PathBuf> = HashSet::new();
        for root in roots {
            if let Ok(entries) = std::fs::read_dir(&root) {
                for ent in entries.flatten() {
                    let p = ent.path();
                    if let Ok(meta) = ent.metadata() {
                        if meta.is_dir() {
                            if let Ok(sub) = std::fs::read_dir(&p) {
                                for s_ent in sub.flatten() {
                                    let sp = s_ent.path();
                                    let fname = s_ent.file_name();
                                    let fname_s = fname.to_string_lossy();
                                    if fname_s.starts_with('.')
                                        || sp.extension().and_then(|e| e.to_str()) != Some("jsonl")
                                    {
                                        continue;
                                    }
                                    if let Ok(sm) = s_ent.metadata() {
                                        if sm.is_file() && sm.len() > 0 && seen_local.insert(sp.clone()) {
                                            files.push((mtime_ms(&sm), sm.len(), sp));
                                        }
                                    }
                                }
                            }
                        } else if meta.is_file() && meta.len() > 0 {
                            let fname = ent.file_name();
                            let fname_s = fname.to_string_lossy();
                            if !fname_s.starts_with('.')
                                && p.extension().and_then(|e| e.to_str()) == Some("jsonl")
                                && seen_local.insert(p.clone())
                            {
                                files.push((mtime_ms(&meta), meta.len(), p));
                            }
                        }
                    }
                }
            }
        }
        files.sort_by(|a, b| b.0.cmp(&a.0));
        if agent_kind == AgentKind::Omp {
            if let Some(ref ep) = exact_omp_path {
                if let Ok(meta) = std::fs::metadata(ep) {
                    if meta.is_file() && meta.len() > 0 {
                        let ep_norm = normalize_path_for_compare(&ep.to_string_lossy());
                        if let Some(pos) = files.iter().position(|(_, _, p)| {
                            normalize_path_for_compare(&p.to_string_lossy()) == ep_norm
                        }) {
                            let exact_item = files.remove(pos);
                            files.insert(0, exact_item);
                        } else {
                            files.insert(0, (mtime_ms(&meta), meta.len(), ep.clone()));
                        }
                    }
                }
            }
        }
        for (mod_ms, bytes, p) in files.into_iter().take(40) {
            let mut cand_cwd: Option<String> = None;
            let mut title = String::new();
            let mut sid = p
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or(agent_kind.as_str())
                .to_string();
            for line in read_head_lines(&p, 65_536) {
                let Ok(v) = serde_json::from_str::<serde_json::Value>(line.trim()) else {
                    continue;
                };
                match v.get("type").and_then(|x| x.as_str()).unwrap_or("") {
                    "session" => {
                        if cand_cwd.is_none() {
                            if let Some(c) = v.get("cwd").and_then(|x| x.as_str()).filter(|s| !s.is_empty()) {
                                cand_cwd = Some(c.to_string());
                            }
                        }
                        if let Some(id) = v.get("id").and_then(|x| x.as_str()).filter(|s| !s.is_empty()) {
                            sid = id.to_string();
                        }
                    }
                    "title" | "title_change" => {
                        if let Some(t) = v.get("title").and_then(|x| x.as_str()).filter(|s| !s.trim().is_empty()) {
                            title = first_line_clean(t, 64);
                        }
                    }
                    "session_info" => {
                        if let Some(t) = v
                            .get("name")
                            .or_else(|| v.get("title"))
                            .and_then(|x| x.as_str())
                            .filter(|s| !s.trim().is_empty())
                        {
                            title = first_line_clean(t, 64);
                        }
                    }
                    "message" if title.is_empty() => {
                        if v.pointer("/message/role").and_then(|x| x.as_str()) == Some("user") {
                            if let Some(s) = v.pointer("/message/content").and_then(|x| x.as_str()) {
                                title = first_line_clean(s, 64);
                            } else if let Some(arr) = v.pointer("/message/content").and_then(|x| x.as_array()) {
                                for b in arr {
                                    if b.get("type").and_then(|x| x.as_str()) == Some("text") {
                                        if let Some(s) = b.get("text").and_then(|x| x.as_str()) {
                                            let clean = first_line_clean(s, 64);
                                            if !clean.is_empty() {
                                                title = clean;
                                                break;
                                            }
                                        }
                                    }
                                }
                            }
                            if title.is_empty() {
                                if let Some(s) = v.pointer("/message/richText/0").and_then(|x| x.as_str()) {
                                    title = first_line_clean(s, 64);
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
            let cwd_rank = cwd_match_rank(cand_cwd.as_deref(), target_cwd);
            let p_str = p.to_string_lossy().into_owned();
            let is_exact = agent_kind == AgentKind::Omp
                && (exact_session_id.as_deref() == Some(sid.as_str())
                    || exact_omp_path.as_ref().is_some_and(|ep| {
                        normalize_path_for_compare(&ep.to_string_lossy())
                            == normalize_path_for_compare(&p_str)
                    }));
            if is_exact {
                exact_session_id = Some(sid.clone());
            }
            let tty_boost = if agent_kind == AgentKind::Omp
                && exact_omp_path.is_none()
                && omp_tty_active.contains(&normalize_path_for_compare(&p_str))
            {
                300
            } else {
                0
            };
            found.push(Scored {
                cand: AgentSessionCandidate {
                    id: sid,
                    agent: agent_kind,
                    path: p_str,
                    title: if title.is_empty() {
                        default_title.into()
                    } else {
                        title
                    },
                    cwd: cand_cwd,
                    modified_ms: mod_ms,
                    file_bytes: bytes,
                    cwd_match: cwd_rank > 0,
                    fingerprint_hits: 0,
                    exact_match: is_exact,
                },
                cwd_rank,
                score: tty_boost,
            });
        }
    }

    // 5. OpenCode SQLite (`opencode.db`: supports v2 `session_v2` and legacy v1 `session`)
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    if want_opencode {
        for (cand, cwd_rank) in discover_local_opencode_sessions(home, target_cwd) {
            found.push(Scored {
                cand,
                cwd_rank,
                score: 0,
            });
        }
    }

    // 6. Hermes Agent SQLite (`~/.hermes/state.db`, `$HERMES_HOME/state.db`, profiles)
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    if want_hermes {
        for (cand, cwd_rank, bonus) in discover_local_hermes_sessions(home, target_cwd) {
            let eff_bonus = if agent_hint == AgentKind::Hermes || cwd_rank > 0 {
                bonus
            } else {
                0
            };
            found.push(Scored {
                cand,
                cwd_rank,
                score: eff_bonus,
            });
        }
    }

    // Score & rank (exact PID match + agent hint + CWD + pane title + live VT screen fingerprints)
    for item in &mut found {
        let mut score = item.score;
        if item.cand.exact_match {
            score += 100_000;
        }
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
            let tail = if let Some((db_path, oc_sid)) = parse_opencode_virtual_path(&item.cand.path)
            {
                #[cfg(not(any(target_os = "ios", target_os = "android")))]
                {
                    read_local_opencode_tail_text(db_path, oc_sid)
                }
                #[cfg(any(target_os = "ios", target_os = "android"))]
                {
                    let _ = (db_path, oc_sid);
                    String::new()
                }
            } else if let Some((db_path, hm_sid)) = parse_hermes_virtual_path(&item.cand.path) {
                #[cfg(not(any(target_os = "ios", target_os = "android")))]
                {
                    read_local_hermes_tail_text(db_path, hm_sid)
                }
                #[cfg(any(target_os = "ios", target_os = "android"))]
                {
                    let _ = (db_path, hm_sid);
                    String::new()
                }
            } else {
                read_tail_decoded_text(std::path::Path::new(&item.cand.path), 160 * 1024)
            };
            if !tail.is_empty() {
                let hits = fps_low.iter().filter(|fp| tail.contains(fp.as_str())).count() as u32;
                item.cand.fingerprint_hits = hits;
                if hits > 0 {
                    item.score += 1500 + (hits as i64) * 400;
                }
            }
        }
    }

    found.sort_by(|a, b| (b.score, b.cand.modified_ms).cmp(&(a.score, a.cand.modified_ms)));
    SessionDiscoveryResult {
        candidates: found.into_iter().take(15).map(|s| s.cand).collect(),
        exact_session_id,
    }
}

/// Pure-Rust line-aligned incremental JSONL file reader for local Windows / Linux / macOS hosts.
pub(crate) fn tail_local_file(
    path: &str,
    mut offset: u64,
    max_init: usize,
    max_chunk: usize,
) -> Result<TailReadResult> {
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
        return Ok(TailReadResult {
            file_bytes: size,
            start_offset: offset,
            reset,
            chunk: String::new(),
        });
    }

    let to_read = ((size - offset) as usize).min(max_chunk);
    file.seek(SeekFrom::Start(offset))?;
    let mut data = vec![0u8; to_read];
    let mut read_total = 0usize;
    while read_total < to_read {
        let n = file.read(&mut data[read_total..])?;
        if n == 0 {
            break;
        }
        read_total += n;
    }
    data.truncate(read_total);

    let mut slice: &[u8] = &data;
    if align_next_nl {
        if let Some(nl) = slice.iter().position(|&b| b == b'\n') {
            offset += (nl + 1) as u64;
            slice = &slice[nl + 1..];
        }
    }
    let start_offset = offset;

    // Avoid returning a torn trailing line while the agent is mid-flush
    let (usable, new_offset) = if let Some(last_nl) = slice.iter().rposition(|&b| b == b'\n') {
        (&slice[..=last_nl], offset + (last_nl + 1) as u64)
    } else if serde_json::from_slice::<serde_json::Value>(slice).is_ok() {
        (slice, offset + slice.len() as u64)
    } else {
        (&[][..], offset)
    };

    Ok(TailReadResult {
        file_bytes: new_offset,
        start_offset,
        reset,
        chunk: String::from_utf8_lossy(usable).into_owned(),
    })
}

/// Pure-Rust line-aligned backward byte-range reader `[actual_start, end_offset)` for local files.
pub(crate) fn read_local_byte_range(
    path: &str,
    end_offset: u64,
    chunk_bytes: usize,
) -> Result<RangeReadResult> {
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

    if end_offset == 0 {
        return Ok(RangeReadResult {
            start_offset: 0,
            end_offset: 0,
            file_bytes: size,
            reset: false,
            chunk: String::new(),
        });
    }
    if end_offset > size {
        return Ok(RangeReadResult {
            start_offset: 0,
            end_offset,
            file_bytes: size,
            reset: true,
            chunk: String::new(),
        });
    }

    let mut try_step = |step: usize| -> Result<Option<(u64, Vec<u8>)>> {
        let req_start = end_offset.saturating_sub(step as u64);
        let to_read = (end_offset - req_start) as usize;
        file.seek(SeekFrom::Start(req_start))?;
        let mut data = vec![0u8; to_read];
        let mut read_total = 0usize;
        while read_total < to_read {
            let n = file.read(&mut data[read_total..])?;
            if n == 0 {
                break;
            }
            read_total += n;
        }
        data.truncate(read_total);
        if req_start == 0 {
            return Ok(Some((0, data)));
        }
        if let Some(nl) = data.iter().position(|&b| b == b'\n') {
            if nl + 1 < data.len() {
                return Ok(Some((req_start + (nl + 1) as u64, data[nl + 1..].to_vec())));
            }
        }
        Ok(None)
    };

    let base_step = chunk_bytes.max(4096);
    let giant_cap = BACKWARD_GIANT_LINE_CAP.max(base_step);
    let picked = match try_step(base_step)? {
        Some(v) => Some(v),
        None if giant_cap > base_step => try_step(giant_cap)?,
        None => None,
    };

    let (start_offset, usable) = match picked {
        Some((s, bytes)) => (s, bytes),
        None => (end_offset.saturating_sub(giant_cap as u64), Vec::new()),
    };

    Ok(RangeReadResult {
        start_offset,
        end_offset,
        file_bytes: size,
        reset: false,
        chunk: String::from_utf8_lossy(&usable).into_owned(),
    })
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
    pane_pids: &[i32],
) -> Result<SessionDiscoveryResult> {
    let cwd_ps = ps_single_quote(cwd.unwrap_or(""));
    let hint_ps = ps_single_quote(match agent_hint {
        AgentKind::Unknown => "",
        other => other.as_str(),
    });
    let title_ps = ps_single_quote(pane_title.unwrap_or(""));
    let fp_json = serde_json::to_string(screen_fingerprints).unwrap_or_else(|_| "[]".to_string());
    let fp_ps = ps_single_quote(&fp_json);
    let pids_json = serde_json::to_string(pane_pids).unwrap_or_else(|_| "[]".to_string());
    let pids_ps = ps_single_quote(&pids_json);

    let script = format!(
        r#"$OutputEncoding = [Console]::OutputEncoding = [System.Text.Encoding]::UTF8
$ErrorActionPreference = 'SilentlyContinue'
$targetCwd = ({cwd_ps}).Trim().Replace('\','/').TrimEnd('/').ToLowerInvariant()
$hint = ({hint_ps}).Trim().ToLowerInvariant()
$paneTitle = ({title_ps}).Trim().ToLowerInvariant()
$fps = @()
try {{ $fps = @(ConvertFrom-Json {fp_ps} | ForEach-Object {{ $_.ToString().Trim().ToLowerInvariant() }} | Where-Object {{ $_.Length -ge 4 }} | Select-Object -First 10) }} catch {{}}
$panePids = @()
try {{ $panePids = @(ConvertFrom-Json {pids_ps} | ForEach-Object {{ [int]$_ }} | Where-Object {{ $_ -gt 0 }} | Select-Object -First 8) }} catch {{}}
$homeDir = $env:USERPROFILE
$exactSessionId = $null
if ((-not $hint -or $hint -eq 'claude') -and $panePids.Count -gt 0) {{
  foreach ($pidNum in $panePids) {{
    $sp = Join-Path $homeDir ('.claude\sessions\' + $pidNum + '.json')
    if (Test-Path $sp) {{
      try {{
        $so = ConvertFrom-Json (Get-Content -LiteralPath $sp -Raw -Encoding UTF8)
        if ($so.sessionId) {{ $exactSessionId = ([string]$so.sessionId).Trim(); break }}
      }} catch {{}}
    }}
  }}
}}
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
if ((-not $hint -or $hint -eq 'claude') -and (Test-Path $claudeRoot)) {{
  $allClaude = @(Get-ChildItem -Path $claudeRoot -Filter '*.jsonl' -Recurse -File | Sort-Object LastWriteTimeUtc -Descending)
  $pickedClaude = New-Object System.Collections.Generic.List[object]
  $seenClaude = @{{}}
  if ($exactSessionId) {{
    foreach ($cf in $allClaude) {{
      if ($cf.BaseName -eq $exactSessionId -and -not $seenClaude.ContainsKey($cf.FullName)) {{
        $seenClaude[$cf.FullName] = $true; $pickedClaude.Add($cf); break
      }}
    }}
  }}
  $targetSlug = if ($targetCwd) {{ ($targetCwd -replace '[:/\\_.]', '-') }} else {{ '' }}
  if ($targetSlug) {{
    foreach ($cf in $allClaude) {{
      if ($cf.Directory.Name.ToLowerInvariant() -eq $targetSlug -and -not $seenClaude.ContainsKey($cf.FullName)) {{
        $seenClaude[$cf.FullName] = $true; $pickedClaude.Add($cf)
        if ($pickedClaude.Count -ge 20) {{ break }}
      }}
    }}
  }}
  foreach ($cf in ($allClaude | Select-Object -First 30)) {{
    if (-not $seenClaude.ContainsKey($cf.FullName)) {{
      $seenClaude[$cf.FullName] = $true; $pickedClaude.Add($cf)
    }}
  }}
  $pickedClaude | ForEach-Object {{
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
    if ($cr -eq 0 -and $targetSlug -and $_.Directory.Name.ToLowerInvariant() -eq $targetSlug) {{
      $cr = 2
      if (-not $cwdVal) {{ $cwdVal = $targetCwd }}
    }}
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
if ((-not $hint -or $hint -eq 'codex') -and (Test-Path $codexRoot)) {{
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
if ((-not $hint -or $hint -eq 'agy') -and (Test-Path $agyRoot)) {{
  Get-ChildItem -Path $agyRoot -Directory | ForEach-Object {{
    $logsDir = Join-Path $_.FullName '.system_generated\logs'
    $tpFull = Join-Path $logsDir 'transcript_full.jsonl'
    $tpCompact = Join-Path $logsDir 'transcript.jsonl'
    $tp = $null
    if ((Test-Path $tpFull) -and ((Get-Item -LiteralPath $tpFull).Length -gt 0)) {{
      $tp = $tpFull
    }} elseif (Test-Path $tpCompact) {{
      $tp = $tpCompact
    }}
    if ($tp) {{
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

# 4. Oh My Pi (omp) & Pi (pi-coding-agent)
$piSpecs = @(
  @{{ agent = 'omp'; def = 'Oh My Pi'; root = (Join-Path $homeDir '.omp\agent\sessions') }},
  @{{ agent = 'pi'; def = 'Pi'; root = (Join-Path $homeDir '.pi\agent\sessions') }}
)
foreach ($spec in $piSpecs) {{
  if ($hint -and $hint -ne $spec.agent) {{ continue }}
  if (Test-Path $spec.root) {{
    Get-ChildItem -Path $spec.root -Filter '*.jsonl' -Recurse -File | Where-Object {{ -not $_.Name.StartsWith('.') }} | Sort-Object LastWriteTimeUtc -Descending | Select-Object -First 30 | ForEach-Object {{
      $cwdVal = $null; $titleVal = ''; $sid = $_.BaseName
      foreach ($l in (Get-Content -LiteralPath $_.FullName -TotalCount 40 -Encoding UTF8)) {{
        if (-not $l.TrimStart().StartsWith('{{')) {{ continue }}
        try {{ $o = ConvertFrom-Json $l }} catch {{ continue }}
        if ($o.type -eq 'session') {{
          if ($o.cwd) {{ $cwdVal = [string]$o.cwd }}
          if ($o.id) {{ $sid = [string]$o.id }}
        }} elseif (($o.type -eq 'title' -or $o.type -eq 'title_change') -and $o.title) {{
          $titleVal = ([string]$o.title).Trim()
        }} elseif ($o.type -eq 'session_info' -and ($o.name -or $o.title)) {{
          $titleVal = ([string](if ($o.name) {{ $o.name }} else {{ $o.title }})).Trim()
        }} elseif (-not $titleVal -and $o.type -eq 'message' -and $o.message.role -eq 'user') {{
          if ($o.message.content -is [string]) {{
            $titleVal = ($o.message.content -split "`n" | Where-Object {{ $_.Trim() }} | Select-Object -First 1).Trim()
          }} elseif ($o.message.content) {{
            foreach ($b in $o.message.content) {{
              if ($b.type -eq 'text' -and $b.text) {{
                $titleVal = (([string]$b.text) -split "`n" | Where-Object {{ $_.Trim() }} | Select-Object -First 1).Trim()
                break
              }}
            }}
          }}
        }}
      }}
      if ($titleVal.Length -gt 64) {{ $titleVal = $titleVal.Substring(0,64) }}
      $cr = CwdRank $cwdVal
      $items.Add([pscustomobject]@{{
        id = $sid; agent = $spec.agent; path = $_.FullName;
        title = if ($titleVal) {{ $titleVal }} else {{ $spec.def }};
        cwd = $cwdVal; modified_ms = [int64](($_.LastWriteTimeUtc - $epoch).TotalMilliseconds);
        file_bytes = [int64]$_.Length; cwd_match = ($cr -gt 0); _cwd_rank = $cr
      }})
    }}
  }}
}}

$fpJsonArg = if ($fps.Count -gt 0) {{ ConvertTo-Json -InputObject @($fps) -Compress }} else {{ '[]' }}
$fpB64Arg = [Convert]::ToBase64String([System.Text.Encoding]::UTF8.GetBytes($fpJsonArg))

# 5. OpenCode SQLite (Windows: %LOCALAPPDATA%\opencode\opencode.db or ~/.local/share/opencode/opencode.db)
if (-not $hint -or $hint -eq 'opencode') {{
  $ocDbs = @()
  if ($env:LOCALAPPDATA) {{ $ocDbs += (Join-Path $env:LOCALAPPDATA 'opencode\opencode.db') }}
  if ($env:APPDATA) {{ $ocDbs += (Join-Path $env:APPDATA 'opencode\opencode.db') }}
  $ocDbs += (Join-Path $homeDir '.local\share\opencode\opencode.db')
  $pyCmd = Get-Command python -ErrorAction SilentlyContinue
  if (-not $pyCmd) {{ $pyCmd = Get-Command py -ErrorAction SilentlyContinue }}
  foreach ($db in ($ocDbs | Select-Object -Unique)) {{
    if (-not (Test-Path $db)) {{ continue }}
    if ($pyCmd) {{
      $pyScript = "import base64,json,sqlite3,sys
con=sqlite3.connect('file:'+sys.argv[1]+'?mode=ro',uri=True,timeout=2.0)
cur=con.cursor()
fps=[str(x).strip().lower() for x in json.loads(base64.b64decode(sys.argv[2]).decode('utf-8')) if isinstance(x,str) and len(str(x).strip())>=4][:12] if len(sys.argv)>2 else []
tcwd=(sys.argv[3] if len(sys.argv)>3 else '').replace('\\\\','/').rstrip('/').lower()
ts={{r[0] for r in cur.execute(""SELECT name FROM sqlite_master WHERE type='table'"").fetchall()}}
q=""SELECT id,title,directory,time_updated,COALESCE(tokens_input,0)+COALESCE(tokens_output,0) FROM {{}} WHERE parent_id IS NULL AND time_archived IS NULL ORDER BY time_updated DESC LIMIT 30""
rows=cur.execute(q.format('session_v2')).fetchall() if 'session_v2' in ts else []
rows=rows or (cur.execute(q.format('session')).fetchall() if 'session' in ts else [])
def collect(o,out):
  st=[(o,0)]
  while st:
    c,d=st.pop()
    if d>4: continue
    if isinstance(c,str) and 4<=len(c)<=12000: out.append(c)
    elif isinstance(c,dict):
      for k,v in c.items():
        if k not in ('encrypted_content','signature','raw_summary'): st.append((v,d+1))
    elif isinstance(c,list):
      for it in c[:30]: st.append((it,d+1))
def oc_hits(sid):
  if not fps: return 0
  ch=[]
  for tbl in ('session_part','part'):
    if tbl not in ts: continue
    for (raw,) in cur.execute(f'SELECT data FROM {{tbl}} WHERE session_id=? ORDER BY time_created DESC LIMIT 30',(sid,)).fetchall():
      if isinstance(raw,str) and raw.strip():
        try: collect(json.loads(raw),ch)
        except Exception: ch.append(raw)
    if ch: break
  t=' '.join(' '.join(ch).split()).lower()
  return sum(1 for fp in fps if fp in t) if t else 0
ranked=sorted(range(len(rows)),key=lambda i:(1 if (tcwd and (rows[i][2] or '').replace('\\\\','/').rstrip('/').lower()==tcwd) else 0,rows[i][3] or 0),reverse=True)
score_ids={{rows[i][0] for i in ranked[:15]}}
out=[{{'id':r[0],'title':r[1] or '','directory':r[2] or '','time_updated':r[3] or 0,'toks':r[4] or 1,'fp_hits':oc_hits(r[0]) if r[0] in score_ids else 0}} for r in rows]
con.close()
print(json.dumps(out))"
      $rawOc = & $pyCmd.Source -c $pyScript $db $fpB64Arg $targetCwd 2>$null
      if ($rawOc) {{
        try {{
          foreach ($r in @(ConvertFrom-Json $rawOc)) {{
            $cr = CwdRank ([string]$r.directory)
            $tval = if ($r.title) {{ ([string]$r.title).Trim() }} else {{ 'OpenCode' }}
            if ($tval.Length -gt 64) {{ $tval = $tval.Substring(0,64) }}
            $items.Add([pscustomobject]@{{
              id = [string]$r.id; agent = 'opencode'; path = ('opencode://' + $db + '#' + [string]$r.id);
              title = $tval; cwd = [string]$r.directory; modified_ms = [int64]$r.time_updated;
              file_bytes = [int64]([Math]::Max([int64]$r.toks, 1)); cwd_match = ($cr -gt 0); _cwd_rank = $cr;
              _fp_hits = [int]($r.fp_hits)
            }})
          }}
        }} catch {{}}
      }}
    }}
  }}
}}

# 6. Hermes Agent SQLite (%USERPROFILE%\.hermes\state.db or %HERMES_HOME%\state.db)
if (-not $hint -or $hint -eq 'hermes') {{
  $hmDbs = @()
  if ($env:HERMES_HOME) {{ $hmDbs += (Join-Path $env:HERMES_HOME 'state.db') }}
  $hmDbs += (Join-Path $homeDir '.hermes\state.db')
  $pyCmd = Get-Command python -ErrorAction SilentlyContinue
  if (-not $pyCmd) {{ $pyCmd = Get-Command py -ErrorAction SilentlyContinue }}
  foreach ($db in ($hmDbs | Select-Object -Unique)) {{
    if (-not (Test-Path $db)) {{ continue }}
    if ($pyCmd) {{
      $pyScript = "import base64,json,sqlite3,sys
con=sqlite3.connect('file:'+sys.argv[1]+'?mode=ro',uri=True,timeout=2.0)
cur=con.cursor()
fps=[str(x).strip().lower() for x in json.loads(base64.b64decode(sys.argv[2]).decode('utf-8')) if isinstance(x,str) and len(str(x).strip())>=4][:12] if len(sys.argv)>2 else []
tcwd=(sys.argv[3] if len(sys.argv)>3 else '').replace('\\\\','/').rstrip('/').lower()
ts={{r[0] for r in cur.execute(""SELECT name FROM sqlite_master WHERE type='table'"").fetchall()}}
cols={{r[1] for r in cur.execute('PRAGMA table_info(sessions)').fetchall()}} if 'sessions' in ts else set()
st='COALESCE(last_activity_at,ended_at,started_at,0)' if 'last_activity_at' in cols else 'COALESCE(ended_at,started_at,0)'
wa='WHERE COALESCE(archived,0)=0' if 'archived' in cols else ''
rows=cur.execute(f'SELECT id,COALESCE(title,""""),COALESCE(cwd,""""),{{st}},COALESCE(input_tokens,0)+COALESCE(output_tokens,0) FROM sessions {{wa}} ORDER BY {{st}} DESC LIMIT 30').fetchall() if 'sessions' in ts else []
mcols={{r[1] for r in cur.execute('PRAGMA table_info(messages)').fetchall()}} if 'messages' in ts else set()
mwa='AND active = 1' if 'active' in mcols else ''
def hm_hits(sid):
  if not fps or 'messages' not in ts: return 0
  ch=[c for (c,) in cur.execute(f""SELECT COALESCE(content,'') FROM messages WHERE session_id=? AND role IN ('user','assistant') {{mwa}} ORDER BY id DESC LIMIT 24"",(sid,)).fetchall() if isinstance(c,str) and c.strip()]
  t=' '.join(' '.join(ch).split()).lower()
  return sum(1 for fp in fps if fp in t) if t else 0
ranked=sorted(range(len(rows)),key=lambda i:(1 if (tcwd and (rows[i][2] or '').replace('\\\\','/').rstrip('/').lower()==tcwd) else 0,rows[i][3] or 0),reverse=True)
score_ids={{rows[i][0] for i in ranked[:15]}}
out=[{{'id':r[0],'title':r[1] or '','cwd':r[2] or '','ts':int(r[3]) if (r[3] or 0)>1e12 else int((r[3] or 0)*1000),'toks':r[4] or 1,'fp_hits':hm_hits(r[0]) if r[0] in score_ids else 0}} for r in rows]
con.close()
print(json.dumps(out))"
      $rawHm = & $pyCmd.Source -c $pyScript $db $fpB64Arg $targetCwd 2>$null
      if ($rawHm) {{
        try {{
          foreach ($r in @(ConvertFrom-Json $rawHm)) {{
            $cr = CwdRank ([string]$r.cwd)
            $tval = if ($r.title) {{ ([string]$r.title).Trim() }} else {{ 'Hermes' }}
            if ($tval.Length -gt 64) {{ $tval = $tval.Substring(0,64) }}
            $items.Add([pscustomobject]@{{
              id = [string]$r.id; agent = 'hermes'; path = ('hermes://' + $db + '#' + [string]$r.id);
              title = $tval; cwd = [string]$r.cwd; modified_ms = [int64]$r.ts;
              file_bytes = [int64]([Math]::Max([int64]$r.toks, 1)); cwd_match = ($cr -gt 0); _cwd_rank = $cr;
              _fp_hits = [int]($r.fp_hits)
            }})
          }}
        }} catch {{}}
      }}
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
  $hits = 0
  if ($fps.Count -gt 0) {{
    if (([string]$it.path).StartsWith('opencode://') -or ([string]$it.path).StartsWith('hermes://')) {{
      if ($null -ne $it._fp_hits) {{ $hits = [int]$it._fp_hits }}
      if ($hits -gt 0) {{ $s += 1500 + ($hits * 400) }}
    }} else {{
      $tail = (Get-Content -LiteralPath $it.path -Tail 80 -Encoding UTF8) -join "`n"
      if ($tail) {{
        $tl2 = $tail.ToLowerInvariant()
        foreach ($fp in $fps) {{ if ($tl2.Contains($fp)) {{ $hits += 1 }} }}
        if ($hits -gt 0) {{ $s += 1500 + ($hits * 400) }}
      }}
    }}
  }}
  $isExact = [bool]($exactSessionId -and ($it.id -eq $exactSessionId))
  if ($isExact) {{ $s += 100000 }}
  [pscustomobject]@{{ score = $s; hits = $hits; exact = $isExact; item = $it }}
}}

$out = @($scored | Sort-Object @{{Expression={{$_.score}};Descending=$true}}, @{{Expression={{$_.item.modified_ms}};Descending=$true}} | Select-Object -First 15 | ForEach-Object {{
  [pscustomobject]@{{
    id = $_.item.id; agent = $_.item.agent; path = $_.item.path; title = $_.item.title;
    cwd = $_.item.cwd; modified_ms = $_.item.modified_ms; file_bytes = $_.item.file_bytes;
    cwd_match = $_.item.cwd_match; fingerprint_hits = [int]$_.hits; exact_match = [bool]$_.exact
  }}
}})
$payload = [pscustomobject]@{{ exact_session_id = $exactSessionId; candidates = $out }}
ConvertTo-Json -InputObject $payload -Depth 5 -Compress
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
    parse_discovery_json_payload(text.trim())
}

async fn tail_remote_windows_file(
    backend: &Arc<Backend>,
    host_id: &str,
    session_path: &str,
    offset: u64,
    max_init: usize,
    max_chunk: usize,
) -> Result<TailReadResult> {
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
  ConvertTo-Json @{{ file_bytes = $size; start_offset = $offset; reset = $reset; data_b64 = '' }} -Compress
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
[int64]$startOffset = $offset
$lastNl = [Array]::LastIndexOf($buf, [byte]10)
$usableLen = 0
if ($lastNl -ge $startIdx) {{
  $usableLen = $lastNl - $startIdx + 1
  $newOffset = $offset + $usableLen
}} else {{
  $newOffset = $offset
}}
$b64 = if ($usableLen -gt 0) {{ [Convert]::ToBase64String($buf, $startIdx, $usableLen) }} else {{ '' }}
ConvertTo-Json @{{ file_bytes = $newOffset; start_offset = $startOffset; reset = $reset; data_b64 = $b64 }} -Compress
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
    let start_offset = resp.start_offset.unwrap_or_else(|| {
        if resp.reset || offset == 0 {
            resp.file_bytes.saturating_sub(chunk.len() as u64)
        } else {
            offset
        }
    });
    Ok(TailReadResult {
        file_bytes: resp.file_bytes,
        start_offset,
        reset: resp.reset,
        chunk,
    })
}

async fn read_remote_windows_byte_range(
    backend: &Arc<Backend>,
    host_id: &str,
    session_path: &str,
    end_offset: u64,
    chunk_bytes: usize,
) -> Result<RangeReadResult> {
    let path_ps = ps_single_quote(session_path);
    let base_step = chunk_bytes.max(4096);
    let giant_cap = BACKWARD_GIANT_LINE_CAP.max(base_step);
    let script = format!(
        r#"$OutputEncoding = [Console]::OutputEncoding = [System.Text.Encoding]::UTF8
$ErrorActionPreference = 'Stop'
$path = {path_ps}
[int64]$endOffset = {end_offset}
[int64]$chunkBytes = {base_step}
[int64]$giantCap = {giant_cap}
if (-not (Test-Path -LiteralPath $path -PathType Leaf)) {{ exit 2 }}
$fi = Get-Item -LiteralPath $path
[int64]$size = $fi.Length
if ($endOffset -eq 0) {{
  ConvertTo-Json @{{ start_offset = 0; end_offset = 0; file_bytes = $size; reset = $false; data_b64 = '' }} -Compress
  exit 0
}}
if ($endOffset -gt $size) {{
  ConvertTo-Json @{{ start_offset = 0; end_offset = $endOffset; file_bytes = $size; reset = $true; data_b64 = '' }} -Compress
  exit 0
}}
function ReadRange([int64]$step) {{
  [int64]$reqStart = [Math]::Max([int64]0, $endOffset - $step)
  [int]$toRead = [int]($endOffset - $reqStart)
  $buf = New-Object byte[] $toRead
  $fs = [System.IO.File]::Open($path, [System.IO.FileMode]::Open, [System.IO.FileAccess]::Read, [System.IO.FileShare]::ReadWrite)
  try {{
    $null = $fs.Seek($reqStart, [System.IO.SeekOrigin]::Begin)
    $readTotal = 0
    while ($readTotal -lt $toRead) {{
      $n = $fs.Read($buf, $readTotal, $toRead - $readTotal)
      if ($n -le 0) {{ break }}
      $readTotal += $n
    }}
  }} finally {{ $fs.Dispose() }}
  if ($reqStart -eq 0) {{
    return @{{ ok = $true; start = [int64]0; b64 = [Convert]::ToBase64String($buf, 0, $readTotal) }}
  }}
  $nl = [Array]::IndexOf($buf, [byte]10, 0, $readTotal)
  if ($nl -ge 0 -and ($nl + 1) -lt $readTotal) {{
    $startIdx = $nl + 1
    $len = $readTotal - $startIdx
    return @{{ ok = $true; start = ($reqStart + $startIdx); b64 = [Convert]::ToBase64String($buf, $startIdx, $len) }}
  }}
  return @{{ ok = $false; start = $reqStart; b64 = '' }}
}}
$res = ReadRange $chunkBytes
if (-not $res.ok -and $giantCap -gt $chunkBytes) {{
  $res = ReadRange $giantCap
}}
ConvertTo-Json @{{ start_offset = [int64]$res.start; end_offset = $endOffset; file_bytes = $size; reset = $false; data_b64 = [string]$res.b64 }} -Compress
"#
    );

    let (code, stdout) = backend
        .exec_host_powershell(host_id, &script, 14, giant_cap * 2)
        .await?;
    if code != 0 {
        return Err(anyhow!(
            "Remote Windows transcript range read failed (exit {code}) for {session_path}"
        ));
    }
    let resp: RangeResponse = serde_json::from_slice(&stdout)
        .context("Failed to decode Windows transcript range response")?;
    let chunk = if resp.data_b64.is_empty() {
        String::new()
    } else {
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(resp.data_b64.trim())
            .context("Failed to decode base64 Windows transcript range chunk")?;
        String::from_utf8_lossy(&bytes).into_owned()
    };
    Ok(RangeReadResult {
        start_offset: resp.start_offset,
        end_offset: resp.end_offset,
        file_bytes: resp.file_bytes,
        reset: resp.reset,
        chunk,
    })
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
    pane_pids: &[i32],
) -> Result<SessionDiscoveryResult> {
    use crate::rex::fs::join_rex_path;

    let mut target_cwd_owned = crate::state::host::normalize_pwd_path(cwd.unwrap_or(""))
        .unwrap_or_else(|| cwd.unwrap_or("").trim().to_string());
    let mut remote_home: Option<String> = None;
    let title_low = pane_title.unwrap_or("").trim().to_ascii_lowercase();
    let fps_low: Vec<String> = screen_fingerprints
        .iter()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| s.chars().count() >= 4)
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
    let want_omp = matches!(agent_hint, AgentKind::Omp | AgentKind::Unknown);
    let want_pi = matches!(agent_hint, AgentKind::Pi | AgentKind::Unknown);
    let want_opencode = matches!(agent_hint, AgentKind::OpenCode | AgentKind::Unknown);
    let want_hermes = matches!(agent_hint, AgentKind::Hermes | AgentKind::Unknown);

    // Deterministic OS-level PID -> sessionId lookup for Claude Code over Rex WS (`~/.claude/sessions/<pid>.json`)
    let mut exact_session_id: Option<String> = None;
    let mut exact_session_cwd: Option<String> = None;
    if want_claude && !pane_pids.is_empty() {
        for &pid in pane_pids.iter().take(6) {
            if pid <= 0 {
                continue;
            }
            let spath = format!("~/.claude/sessions/{pid}.json");
            if let Ok((sz, _, bytes)) = fs
                .download_file(
                    host_id,
                    base_url,
                    session_id,
                    block_id,
                    &spath,
                    16 * 1024,
                    false,
                    None,
                )
                .await
            {
                if sz > 0 {
                    if let Ok(v) = serde_json::from_slice::<serde_json::Value>(&bytes) {
                        if let Some(sid) = v
                            .get("sessionId")
                            .and_then(|x| x.as_str())
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        {
                            exact_session_id = Some(sid.to_string());
                            exact_session_cwd = v
                                .get("cwd")
                                .and_then(|x| x.as_str())
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(String::from);
                            break;
                        }
                    }
                }
            }
        }
    }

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
                let exact_slug = exact_session_cwd
                    .as_deref()
                    .map(|c| encode_claude_project_slug(c).to_ascii_lowercase())
                    .unwrap_or_default();
                let mut proj_dirs: Vec<String> = proj_res
                    .entries
                    .into_iter()
                    .filter(|e| !e.file && !e.name.starts_with('.'))
                    .map(|e| e.name)
                    .collect();
                proj_dirs.sort_by_key(|name| {
                    let nl = name.to_ascii_lowercase();
                    if !exact_slug.is_empty() && nl == exact_slug {
                        0
                    } else if !target_slug.is_empty() && nl == target_slug {
                        1
                    } else if !target_slug.is_empty() && (nl.contains(&target_slug) || target_slug.contains(&nl)) {
                        2
                    } else {
                        3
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
                        let mut jsonl_files: Vec<_> = files_res
                            .entries
                            .into_iter()
                            .filter(|e| e.file && e.name.ends_with(".jsonl"))
                            .collect();
                        if let Some(ref exact_sid) = exact_session_id {
                            let want_name = format!("{exact_sid}.jsonl");
                            if let Some(pos) = jsonl_files.iter().position(|e| e.name == want_name) {
                                let exact_ent = jsonl_files.remove(pos);
                                jsonl_files.insert(0, exact_ent);
                            }
                        }
                        jsonl_files.truncate(10);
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
                    let mut cwd_rank = cwd_match_rank(cand_cwd.as_deref(), target_cwd);
                    if cwd_rank == 0 && !target_slug.is_empty() && dname.to_ascii_lowercase() == target_slug {
                        cwd_rank = 2;
                        if cand_cwd.is_none() {
                            cand_cwd = Some(target_cwd.to_string());
                        }
                    }
                    let is_exact = exact_session_id.as_deref() == Some(id.as_str());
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
                                    fingerprint_hits: 0,
                                    exact_match: is_exact,
                                },
                                cwd_rank,
                                score: 0,
                                tail_lower: normalize_tail_for_fingerprints(&decoded_parts),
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
                            fingerprint_hits: 0,
                            exact_match: false,
                        },
                        cwd_rank,
                        score: 0,
                        tail_lower: normalize_tail_for_fingerprints(&decoded_parts),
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

        let mut all_hist_cids: Vec<(String, Option<String>, u64, i32, String, String)> = Vec::new();
        let mut hist_idx_by_cid: HashMap<String, usize> = HashMap::new();
        let mut hist_displays_count: HashMap<String, usize> = HashMap::new();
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
                let disp_raw = v
                    .get("display")
                    .and_then(|x| x.as_str())
                    .map(str::trim)
                    .unwrap_or("");
                let is_slash = v.get("type").and_then(|x| x.as_str()) == Some("slash_command")
                    || disp_raw.starts_with('/');
                if seen_cids.insert(cid.to_string()) {
                    let ws = v
                        .get("workspace")
                        .and_then(|x| x.as_str())
                        .filter(|s| !s.is_empty())
                        .map(String::from);
                    let ts = v.get("timestamp").and_then(|x| x.as_u64()).unwrap_or(0);
                    let rank = cwd_match_rank(ws.as_deref(), target_cwd);
                    let hist_title = if !is_slash && !disp_raw.is_empty() {
                        first_line_clean(disp_raw, 64)
                    } else {
                        String::new()
                    };
                    let mut hist_tail = String::new();
                    if !is_slash && !disp_raw.is_empty() {
                        hist_tail.push_str(&disp_raw.to_ascii_lowercase());
                        hist_displays_count.insert(cid.to_string(), 1);
                    }
                    let idx = all_hist_cids.len();
                    hist_idx_by_cid.insert(cid.to_string(), idx);
                    all_hist_cids.push((cid.to_string(), ws, ts, rank, hist_title, hist_tail));
                } else if !is_slash && !disp_raw.is_empty() {
                    if let Some(&idx) = hist_idx_by_cid.get(cid) {
                        let cnt = hist_displays_count.entry(cid.to_string()).or_insert(0);
                        if *cnt < 6 {
                            let entry = &mut all_hist_cids[idx];
                            if entry.4.is_empty() {
                                entry.4 = first_line_clean(disp_raw, 64);
                            }
                            if !entry.5.is_empty() {
                                entry.5.push('\n');
                            }
                            entry.5.push_str(&disp_raw.to_ascii_lowercase());
                            *cnt += 1;
                        }
                    }
                }
            }
        }
        // Prioritize workspace-matching conversations BEFORE truncating so older active panes
        // (e.g. clipboardSync) are never evicted by newer conversations from other workspaces.
        all_hist_cids.sort_by(|a, b| (b.3, b.2).cmp(&(a.3, a.2)));
        let has_exact_ws_match = !target_cwd.is_empty() && all_hist_cids.iter().any(|x| x.3 == 2);
        let probe_limit = if has_exact_ws_match { 8 } else { 15 };
        let mut ordered_cids: Vec<(String, Option<String>, u64, String, String)> = all_hist_cids
            .into_iter()
            .take(probe_limit)
            .map(|(cid, ws, ts, _, htitle, htail)| (cid, ws, ts, htitle, htail))
            .collect();

        if ordered_cids.len() < 8 && !has_exact_ws_match {
            for name in brain_dir_entries {
                if seen_cids.insert(name.clone()) {
                    ordered_cids.push((name, None, 0, String::new(), String::new()));
                    if ordered_cids.len() >= 14 {
                        break;
                    }
                }
            }
        }

        for (cid, hist_ws, hist_ts, hist_title, hist_tail) in ordered_cids {
            let conv_dir = join_rex_path(&base_brain, &cid);
            let sys_dir = join_rex_path(&conv_dir, ".system_generated");
            let logs_dir = join_rex_path(&sys_dir, "logs");
            let full_path = join_rex_path(&logs_dir, "transcript_full.jsonl");
            let compact_path = join_rex_path(&logs_dir, "transcript.jsonl");
            let full_dl = fs
                .download_file(
                    host_id,
                    base_url,
                    session_id,
                    block_id,
                    &full_path,
                    128 * 1024,
                    true,
                    None,
                )
                .await;
            let (tpath, dl_res) = match full_dl {
                Ok((size, truncated, bytes)) if size > 0 => {
                    (full_path, Ok((size, truncated, bytes)))
                }
                Err(ref e) if e.to_string().contains("timed out") => (full_path, full_dl),
                _ => {
                    let compact_dl = fs
                        .download_file(
                            host_id,
                            base_url,
                            session_id,
                            block_id,
                            &compact_path,
                            96 * 1024,
                            true,
                            None,
                        )
                        .await;
                    (compact_path, compact_dl)
                }
            };
            let (size, truncated, tail_bytes) = match dl_res {
                Ok(v) => v,
                Err(_) => {
                    // Never drop an active `history.jsonl`-backed conversation if downloading a
                    // multi-MB transcript times out over Tailscale/cellular during discovery!
                    if hist_ws.is_some() || hist_ts > 0 {
                        let cwd_rank = cwd_match_rank(hist_ws.as_deref(), target_cwd);
                        found.push(Scored {
                            cand: AgentSessionCandidate {
                                id: cid,
                                agent: AgentKind::Agy,
                                path: tpath,
                                title: if hist_title.is_empty() {
                                    "Antigravity".into()
                                } else {
                                    hist_title
                                },
                                cwd: hist_ws,
                                modified_ms: hist_ts,
                                file_bytes: 1,
                                cwd_match: cwd_rank > 0,
                                fingerprint_hits: 0,
                                exact_match: false,
                            },
                            cwd_rank,
                            score: 0,
                            tail_lower: normalize_tail_for_fingerprints(&[hist_tail]),
                        });
                    }
                    continue;
                }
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
            let mut title = hist_title;
            let mut cand_cwd: Option<String> = hist_ws;
            let mut mod_ms = hist_ts;
            let mut decoded_parts = Vec::new();
            if !hist_tail.is_empty() {
                decoded_parts.push(hist_tail);
            }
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
                    fingerprint_hits: 0,
                    exact_match: false,
                },
                cwd_rank,
                score: 0,
                tail_lower: normalize_tail_for_fingerprints(&decoded_parts),
            });
        }
    }

    // 4. Oh My Pi (`omp`) & Pi (`pi-coding-agent`) over Rex WebSocket
    let pi_ws_specs: &[(bool, AgentKind, &str, &str)] = &[
        (want_omp, AgentKind::Omp, "Oh My Pi", "~/.omp/agent/sessions"),
        (want_pi, AgentKind::Pi, "Pi", "~/.pi/agent/sessions"),
    ];
    for &(wanted, agent_kind, default_title, root_rel) in pi_ws_specs {
        if !wanted {
            continue;
        }
        let Ok(root_res) = fs
            .list_dir(host_id, base_url, session_id, block_id, root_rel, false, None)
            .await
        else {
            continue;
        };
        if root_res.status != "ok" {
            continue;
        }
        if remote_home.is_none() {
            let suffix_posix = root_rel.trim_start_matches('~');
            let suffix_win = suffix_posix.replace('/', "\\");
            if let Some(h) = root_res
                .path
                .strip_suffix(suffix_posix)
                .or_else(|| root_res.path.strip_suffix(&suffix_win))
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
            encode_claude_project_slug(target_cwd)
                .trim_matches('-')
                .to_ascii_lowercase()
        };
        let target_leaf = target_cwd
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or("")
            .to_ascii_lowercase();
        let mut proj_dirs: Vec<String> = root_res
            .entries
            .into_iter()
            .filter(|e| !e.file && !e.name.starts_with('.'))
            .map(|e| e.name)
            .collect();
        proj_dirs.sort_by_key(|name| {
            let nl = name.trim_matches('-').to_ascii_lowercase();
            if !target_slug.is_empty() && (nl == target_slug || target_slug.ends_with(&nl)) {
                0
            } else if !target_leaf.is_empty() && nl.ends_with(&target_leaf) {
                1
            } else {
                2
            }
        });
        let base_root = if root_res.path.is_empty() {
            root_rel.to_string()
        } else {
            root_res.path
        };
        for dname in proj_dirs.into_iter().take(6) {
            let pdir = join_rex_path(&base_root, &dname);
            let Ok(files_res) = fs
                .list_dir(host_id, base_url, session_id, block_id, &pdir, true, None)
                .await
            else {
                continue;
            };
            if files_res.status != "ok" {
                continue;
            }
            let dir_abs = if files_res.path.is_empty() {
                pdir
            } else {
                files_res.path
            };
            let mut jsonl_files: Vec<_> = files_res
                .entries
                .into_iter()
                .filter(|e| e.file && !e.name.starts_with('.') && e.name.ends_with(".jsonl"))
                .collect();
            // Filenames begin with ISO timestamp `YYYY-MM-DDTHH-MM-SS...`, so reverse name sort is newest-first
            jsonl_files.sort_by(|a, b| b.name.cmp(&a.name));
            for ent in jsonl_files.into_iter().take(8) {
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
                let mut sid = ent.name.trim_end_matches(".jsonl").to_string();
                let mut mod_ms = 0u64;
                let mut decoded_parts = Vec::new();
                for line in text.lines() {
                    let Ok(v) = serde_json::from_str::<serde_json::Value>(line.trim()) else {
                        continue;
                    };
                    if let Some(ts) = v
                        .get("timestamp")
                        .and_then(|x| x.as_str())
                        .and_then(parse_iso_timestamp_ms)
                    {
                        mod_ms = mod_ms.max(ts);
                    }
                    match v.get("type").and_then(|x| x.as_str()).unwrap_or("") {
                        "session" => {
                            if cand_cwd.is_none() {
                                if let Some(c) = v.get("cwd").and_then(|x| x.as_str()).filter(|s| !s.is_empty()) {
                                    cand_cwd = Some(c.to_string());
                                }
                            }
                            if let Some(id) = v.get("id").and_then(|x| x.as_str()).filter(|s| !s.is_empty()) {
                                sid = id.to_string();
                            }
                        }
                        "title" | "title_change" => {
                            if let Some(t) = v.get("title").and_then(|x| x.as_str()).filter(|s| !s.trim().is_empty()) {
                                title = first_line_clean(t, 64);
                            }
                        }
                        "session_info" => {
                            if let Some(t) = v
                                .get("name")
                                .or_else(|| v.get("title"))
                                .and_then(|x| x.as_str())
                                .filter(|s| !s.trim().is_empty())
                            {
                                title = first_line_clean(t, 64);
                            }
                        }
                        "message" if title.is_empty() => {
                            if v.pointer("/message/role").and_then(|x| x.as_str()) == Some("user") {
                                if let Some(s) = v.pointer("/message/content").and_then(|x| x.as_str()) {
                                    title = first_line_clean(s, 64);
                                } else if let Some(arr) = v.pointer("/message/content").and_then(|x| x.as_array()) {
                                    for b in arr {
                                        if b.get("type").and_then(|x| x.as_str()) == Some("text") {
                                            if let Some(s) = b.get("text").and_then(|x| x.as_str()) {
                                                let clean = first_line_clean(s, 64);
                                                if !clean.is_empty() {
                                                    title = clean;
                                                    break;
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        _ => {}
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
                            16 * 1024,
                            false,
                            None,
                        )
                        .await
                    {
                        for line in String::from_utf8_lossy(&head_bytes).lines() {
                            let Ok(v) = serde_json::from_str::<serde_json::Value>(line.trim()) else {
                                continue;
                            };
                            match v.get("type").and_then(|x| x.as_str()).unwrap_or("") {
                                "session" => {
                                    if cand_cwd.is_none() {
                                        if let Some(c) = v.get("cwd").and_then(|x| x.as_str()).filter(|s| !s.is_empty()) {
                                            cand_cwd = Some(c.to_string());
                                        }
                                    }
                                    if let Some(id) = v.get("id").and_then(|x| x.as_str()).filter(|s| !s.is_empty()) {
                                        sid = id.to_string();
                                    }
                                }
                                "title" | "title_change" => {
                                    if let Some(t) = v.get("title").and_then(|x| x.as_str()).filter(|s| !s.trim().is_empty()) {
                                        title = first_line_clean(t, 64);
                                    }
                                }
                                "session_info" => {
                                    if let Some(t) = v
                                        .get("name")
                                        .or_else(|| v.get("title"))
                                        .and_then(|x| x.as_str())
                                        .filter(|s| !s.trim().is_empty())
                                    {
                                        title = first_line_clean(t, 64);
                                    }
                                }
                                _ => {}
                            }
                            if cand_cwd.is_some() && !title.is_empty() {
                                break;
                            }
                        }
                    }
                }
                let cwd_rank = cwd_match_rank(cand_cwd.as_deref(), target_cwd);
                found.push(Scored {
                    cand: AgentSessionCandidate {
                        id: sid,
                        agent: agent_kind,
                        path: fpath,
                        title: if title.is_empty() {
                            default_title.into()
                        } else {
                            title
                        },
                        cwd: cand_cwd,
                        modified_ms: mod_ms,
                        file_bytes: size,
                        cwd_match: cwd_rank > 0,
                        fingerprint_hits: 0,
                        exact_match: false,
                    },
                    cwd_rank,
                    score: 0,
                    tail_lower: normalize_tail_for_fingerprints(&decoded_parts),
                });
            }
        }
    }

    // 5. OpenCode (`~/.local/share/opencode/opencode.db` or `~/AppData/Local/opencode/opencode.db`)
    //    Synced cleanly via Rex WS `list_dir` + `download_file` (base DB cached + WAL refreshed).
    if want_opencode {
        for oc_dir_rel in ["~/.local/share/opencode", "~/AppData/Local/opencode"] {
            let Ok(dir_res) = fs
                .list_dir(host_id, base_url, session_id, block_id, oc_dir_rel, true, None)
                .await
            else {
                continue;
            };
            if dir_res.status != "ok" {
                continue;
            }
            if !dir_res.entries.iter().any(|e| e.file && e.name == "opencode.db") {
                continue;
            }
            if remote_home.is_none() {
                if let Some(h) = dir_res
                    .path
                    .strip_suffix("/.local/share/opencode")
                    .or_else(|| dir_res.path.strip_suffix("\\AppData\\Local\\opencode"))
                    .or_else(|| dir_res.path.strip_suffix("/AppData/Local/opencode"))
                {
                    if !h.is_empty() {
                        remote_home = Some(h.to_string());
                        target_cwd_owned =
                            expand_tilde_with_home(&target_cwd_owned, remote_home.as_deref());
                    }
                }
            }
            let dir_abs = if dir_res.path.is_empty() {
                oc_dir_rel.to_string()
            } else {
                dir_res.path.clone()
            };
            let remote_db_path = join_rex_path(&dir_abs, "opencode.db");
            let local_db = match sync_rex_ws_opencode_db(
                fs,
                host_id,
                base_url,
                session_id,
                block_id,
                &dir_abs,
                &remote_db_path,
                Some(&dir_res.entries),
                false,
            )
            .await
            {
                Ok(p) => p,
                Err(err) => {
                    log::debug!("OpenCode Rex WS sync failed for {remote_db_path}: {err:#}");
                    continue;
                }
            };

            let target_cwd_for_task = target_cwd_owned.clone();
            let remote_db_for_task = remote_db_path.clone();
            let fps_present = !fps_low.is_empty();
            let mut oc_rows = {
                let db_clone = local_db.clone();
                tokio::task::spawn_blocking(move || {
                    discover_opencode_sessions_in_db(
                        &db_clone,
                        &remote_db_for_task,
                        &target_cwd_for_task,
                        true,
                        fps_present,
                    )
                })
                .await
                .unwrap_or_default()
            };

            // If cached base DB raced a remote WAL checkpoint, force-refresh full DB once.
            if oc_rows.is_empty() {
                if let Ok(fresh_db) = sync_rex_ws_opencode_db(
                    fs,
                    host_id,
                    base_url,
                    session_id,
                    block_id,
                    &dir_abs,
                    &remote_db_path,
                    Some(&dir_res.entries),
                    true,
                )
                .await
                {
                    let target_cwd_for_task = target_cwd_owned.clone();
                    let remote_db_for_task = remote_db_path.clone();
                    oc_rows = tokio::task::spawn_blocking(move || {
                        discover_opencode_sessions_in_db(
                            &fresh_db,
                            &remote_db_for_task,
                            &target_cwd_for_task,
                            true,
                            fps_present,
                        )
                    })
                    .await
                    .unwrap_or_default();
                }
            }

            for (cand, cwd_rank, tail_lower) in oc_rows {
                found.push(Scored {
                    cand,
                    cwd_rank,
                    score: 0,
                    tail_lower,
                });
            }
            break;
        }
    }

    // 6. Hermes Agent SQLite (`~/.hermes/state.db` + live WAL mirror via Rex WS)
    if want_hermes {
        if let Ok(dir_res) = fs
            .list_dir(host_id, base_url, session_id, block_id, "~/.hermes", true, None)
            .await
        {
            if dir_res.status == "ok" && dir_res.entries.iter().any(|e| e.file && e.name == "state.db")
            {
                if remote_home.is_none() {
                    if let Some(h) = dir_res
                        .path
                        .strip_suffix("/.hermes")
                        .or_else(|| dir_res.path.strip_suffix("\\.hermes"))
                    {
                        if !h.is_empty() {
                            remote_home = Some(h.to_string());
                            target_cwd_owned =
                                expand_tilde_with_home(&target_cwd_owned, remote_home.as_deref());
                        }
                    }
                }
                let dir_abs = if dir_res.path.is_empty() {
                    "~/.hermes".to_string()
                } else {
                    dir_res.path.clone()
                };
                let remote_db_path = join_rex_path(&dir_abs, "state.db");
                match sync_rex_ws_sqlite_db(
                    fs,
                    host_id,
                    base_url,
                    session_id,
                    block_id,
                    &dir_abs,
                    &remote_db_path,
                    "state.db",
                    Some(&dir_res.entries),
                    false,
                )
                .await
                {
                    Ok(local_db) => {
                        let target_cwd_for_task = target_cwd_owned.clone();
                        let remote_db_for_task = remote_db_path.clone();
                        let fps_present = !fps_low.is_empty();
                        let mut hm_rows = {
                            let db_clone = local_db.clone();
                            tokio::task::spawn_blocking(move || {
                                discover_hermes_sessions_in_db(
                                    &db_clone,
                                    &remote_db_for_task,
                                    &target_cwd_for_task,
                                    true,
                                    fps_present,
                                )
                            })
                            .await
                            .unwrap_or_default()
                        };

                        if hm_rows.is_empty() {
                            if let Ok(fresh_db) = sync_rex_ws_sqlite_db(
                                fs,
                                host_id,
                                base_url,
                                session_id,
                                block_id,
                                &dir_abs,
                                &remote_db_path,
                                "state.db",
                                Some(&dir_res.entries),
                                true,
                            )
                            .await
                            {
                                let target_cwd_for_task = target_cwd_owned.clone();
                                let remote_db_for_task = remote_db_path.clone();
                                hm_rows = tokio::task::spawn_blocking(move || {
                                    discover_hermes_sessions_in_db(
                                        &fresh_db,
                                        &remote_db_for_task,
                                        &target_cwd_for_task,
                                        true,
                                        fps_present,
                                    )
                                })
                                .await
                                .unwrap_or_default();
                            }
                        }

                        for (cand, cwd_rank, bonus, tail_lower) in hm_rows {
                            let eff_bonus = if agent_hint == AgentKind::Hermes || cwd_rank > 0 {
                                bonus
                            } else {
                                0
                            };
                            found.push(Scored {
                                cand,
                                cwd_rank,
                                score: eff_bonus,
                                tail_lower,
                            });
                        }
                    }
                    Err(err) => {
                        log::debug!("Hermes Rex WS sync failed for {remote_db_path}: {err:#}");
                    }
                }
            }
        }
    }

    let target_cwd = target_cwd_owned.as_str();
    for item in &mut found {
        let mut score = item.score;
        if item.cand.exact_match {
            score += 100_000;
        }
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
                .count() as u32;
            item.cand.fingerprint_hits = hits;
            if hits > 0 {
                score += 1500 + (hits as i64) * 400;
            }
        }
        item.score = score;
    }

    found.sort_by(|a, b| (b.score, b.cand.modified_ms).cmp(&(a.score, a.cand.modified_ms)));
    Ok(SessionDiscoveryResult {
        candidates: found.into_iter().take(15).map(|s| s.cand).collect(),
        exact_session_id,
    })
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
) -> Result<TailReadResult> {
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
        return Ok(TailReadResult {
            file_bytes: total_bytes,
            start_offset: prev_offset,
            reset: false,
            chunk: String::new(),
        });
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

    let start_offset = if truncated {
        total_bytes.saturating_sub(usable.len() as u64)
    } else {
        0
    };

    // Because Rex `download_begin` streams the file (keeping last `max_init`), always return
    // `reset = true` so `fetch_transcript_snapshot` cleanly replaces the buffer without duplication.
    Ok(TailReadResult {
        file_bytes: total_bytes,
        start_offset,
        reset: true,
        chunk: String::from_utf8_lossy(usable).into_owned(),
    })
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

// ============================================================================
// OpenCode SQLite Discovery & Session Fetch (v2 `session_v2` + legacy v1)
// ============================================================================

async fn fetch_opencode_session_jsonl(
    backend: &Arc<Backend>,
    host_id: &str,
    db_path: &str,
    session_id: &str,
) -> Result<String> {
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    if backend.is_local_host(host_id) {
        let db = db_path.to_string();
        let sid = session_id.to_string();
        return tokio::task::spawn_blocking(move || read_local_opencode_session_jsonl(&db, &sid))
            .await
            .map_err(|e| anyhow!("Local OpenCode SQLite read task failed: {e}"))?;
    }

    // Direct WebSocket / Tailscale Rex host (ws://, wss://, http://, https://) -> zero SSH!
    if let Some((base_url, sid, bid, true)) = backend.rex_fs_anchor(host_id) {
        return fetch_rex_ws_opencode_session(
            &backend.rex_fs,
            host_id,
            &base_url,
            &sid,
            &bid,
            db_path,
            session_id,
        )
        .await;
    }

    if backend.host_remote_os(host_id) == crate::shells::RemoteOs::Windows
        || looks_like_windows_path(db_path)
    {
        match fetch_remote_windows_opencode_session(backend, host_id, db_path, session_id).await {
            Ok(v) => return Ok(v),
            Err(err) => {
                if let Some((base_url, sid, bid, _)) = backend.rex_fs_anchor(host_id) {
                    return fetch_rex_ws_opencode_session(
                        &backend.rex_fs,
                        host_id,
                        &base_url,
                        &sid,
                        &bid,
                        db_path,
                        session_id,
                    )
                    .await;
                }
                return Err(err);
            }
        }
    }

    let shell_res = backend
        .exec_host_shell(
            host_id,
            FETCH_OPENCODE_SESSION_SH,
            &[db_path, session_id],
            14,
            MAX_CHUNK_BYTES * 2,
        )
        .await;
    let (code, stdout) = match shell_res {
        Ok(pair) => pair,
        Err(err) => {
            if let Some((base_url, sid, bid, _)) = backend.rex_fs_anchor(host_id) {
                return fetch_rex_ws_opencode_session(
                    &backend.rex_fs,
                    host_id,
                    &base_url,
                    &sid,
                    &bid,
                    db_path,
                    session_id,
                )
                .await;
            }
            return Err(err);
        }
    };
    if code != 0 && stdout.is_empty() {
        return Err(anyhow!(
            "Failed to read OpenCode session {session_id} from {db_path} (exit {code})"
        ));
    }
    Ok(String::from_utf8_lossy(&stdout).into_owned())
}

const MAX_OPENCODE_REX_DB_BYTES: usize = 128 * 1024 * 1024;
const MAX_OPENCODE_REX_WAL_BYTES: usize = 32 * 1024 * 1024;

struct RexOpencodeMirrorState {
    last_db_size: u64,
    last_wal_size: u64,
    last_synced: Instant,
}

fn rex_opencode_mirror_locks() -> &'static tokio::sync::Mutex<HashMap<(String, String), Arc<tokio::sync::Mutex<RexOpencodeMirrorState>>>> {
    static LOCKS: OnceLock<
        tokio::sync::Mutex<HashMap<(String, String), Arc<tokio::sync::Mutex<RexOpencodeMirrorState>>>>,
    > = OnceLock::new();
    LOCKS.get_or_init(|| tokio::sync::Mutex::new(HashMap::new()))
}

fn remote_parent_dir(path: &str) -> String {
    let trimmed = path.trim_end_matches(['/', '\\']);
    if let Some(pos) = trimmed.rfind(['/', '\\']) {
        if pos == 0 {
            "/".to_string()
        } else {
            trimmed[..pos].to_string()
        }
    } else {
        "~/.local/share/opencode".to_string()
    }
}

fn opencode_mirror_dir(host_id: &str, remote_db_path: &str) -> std::path::PathBuf {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    host_id.hash(&mut h);
    remote_db_path.hash(&mut h);
    opencode_rex_cache_root().join(format!("{:016x}", h.finish()))
}

#[allow(clippy::too_many_arguments)]
async fn sync_rex_ws_opencode_db(
    fs: &crate::rex::fs::RexFsPool,
    host_id: &str,
    base_url: &str,
    session_id: &str,
    block_id: &str,
    remote_dir: &str,
    remote_db_path: &str,
    known_entries: Option<&[crate::rex::fs::RexFsEntry]>,
    force_full_db: bool,
) -> Result<std::path::PathBuf> {
    sync_rex_ws_sqlite_db(
        fs,
        host_id,
        base_url,
        session_id,
        block_id,
        remote_dir,
        remote_db_path,
        "opencode.db",
        known_entries,
        force_full_db,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn sync_rex_ws_sqlite_db(
    fs: &crate::rex::fs::RexFsPool,
    host_id: &str,
    base_url: &str,
    session_id: &str,
    block_id: &str,
    remote_dir: &str,
    remote_db_path: &str,
    db_filename: &str,
    known_entries: Option<&[crate::rex::fs::RexFsEntry]>,
    force_full_db: bool,
) -> Result<std::path::PathBuf> {
    use crate::rex::fs::join_rex_path;

    let key = (host_id.to_string(), remote_db_path.to_string());
    let entry_lock = {
        let mut map = rex_opencode_mirror_locks().lock().await;
        map.entry(key)
            .or_insert_with(|| {
                Arc::new(tokio::sync::Mutex::new(RexOpencodeMirrorState {
                    last_db_size: 0,
                    last_wal_size: 0,
                    last_synced: Instant::now()
                        .checked_sub(Duration::from_secs(60))
                        .unwrap_or_else(Instant::now),
                }))
            })
            .clone()
    };
    let mut state = entry_lock.lock().await;

    let owned_entries;
    let entries: &[crate::rex::fs::RexFsEntry] = if let Some(e) = known_entries {
        e
    } else {
        let dir_res = fs
            .list_dir(host_id, base_url, session_id, block_id, remote_dir, true, None)
            .await
            .with_context(|| format!("list remote SQLite dir {remote_dir}"))?;
        if dir_res.status != "ok" {
            return Err(anyhow!(
                "remote SQLite dir {remote_dir} unavailable (status={})",
                dir_res.status
            ));
        }
        owned_entries = dir_res.entries;
        &owned_entries
    };

    let wal_filename = format!("{db_filename}-wal");
    let shm_filename = format!("{db_filename}-shm");
    let db_entry = entries
        .iter()
        .find(|e| e.file && e.name == db_filename)
        .ok_or_else(|| anyhow!("{db_filename} not found in {remote_dir}"))?;
    let db_size_opt = db_entry.size;
    if let Some(sz) = db_size_opt {
        if sz > MAX_OPENCODE_REX_DB_BYTES as u64 {
            return Err(anyhow!(
                "remote {db_filename} is too large ({} MB > {} MB)",
                sz / (1024 * 1024),
                MAX_OPENCODE_REX_DB_BYTES / (1024 * 1024)
            ));
        }
    }
    let wal_entry = entries.iter().find(|e| e.file && e.name == wal_filename);
    let wal_size_opt = wal_entry.and_then(|e| e.size);

    let mirror_dir = opencode_mirror_dir(host_id, remote_db_path);
    std::fs::create_dir_all(&mirror_dir)
        .with_context(|| format!("create SQLite mirror dir {}", mirror_dir.display()))?;
    let local_db = mirror_dir.join(db_filename);
    let local_wal = mirror_dir.join(&wal_filename);
    let local_shm = mirror_dir.join(&shm_filename);

    let local_db_len = std::fs::metadata(&local_db).map(|m| m.len()).unwrap_or(0);
    let wal_known_shrank = wal_size_opt.is_some_and(|w| state.last_wal_size > 0 && w < state.last_wal_size);
    let need_db_check = force_full_db
        || local_db_len == 0
        || state.last_db_size == 0
        || local_db_len != state.last_db_size
        || db_size_opt.is_some_and(|s| s > 0 && s != state.last_db_size)
        || wal_known_shrank
        || state.last_synced.elapsed() >= Duration::from_secs(30);

    let mut base_db_updated = false;
    if need_db_check {
        let skip_eq = if !force_full_db
            && !wal_known_shrank
            && local_db_len > 0
            && local_db_len == state.last_db_size
        {
            Some(state.last_db_size)
        } else {
            None
        };
        let (actual_size, truncated, bytes) = fs
            .download_file(
                host_id,
                base_url,
                session_id,
                block_id,
                remote_db_path,
                MAX_OPENCODE_REX_DB_BYTES,
                false,
                skip_eq,
            )
            .await
            .with_context(|| format!("download remote {remote_db_path}"))?;
        if !bytes.is_empty() {
            if truncated {
                return Err(anyhow!(
                    "incomplete remote {db_filename} download ({} bytes, truncated={truncated})",
                    bytes.len()
                ));
            }
            let tmp = mirror_dir.join(format!("{db_filename}.tmp"));
            std::fs::write(&tmp, &bytes)?;
            std::fs::rename(&tmp, &local_db)?;
            let _ = std::fs::remove_file(&local_shm);
            state.last_db_size = actual_size.max(bytes.len() as u64);
            base_db_updated = true;
        } else if skip_eq.is_some() && actual_size == local_db_len {
            state.last_db_size = actual_size;
        } else {
            return Err(anyhow!(
                "empty remote {db_filename} download (reported={actual_size})"
            ));
        }
    }

    let wal_present = wal_entry.is_some() && wal_size_opt != Some(0);
    let wal_within_limit = wal_size_opt.is_none_or(|s| s <= MAX_OPENCODE_REX_WAL_BYTES as u64);
    let need_wal = wal_present
        && wal_within_limit
        && (base_db_updated
            || force_full_db
            || !local_wal.is_file()
            || wal_size_opt.is_some_and(|s| s != state.last_wal_size)
            || state.last_synced.elapsed() >= Duration::from_secs(2));

    if need_wal {
        let remote_wal_path = join_rex_path(remote_dir, &wal_filename);
        match fs
            .download_file(
                host_id,
                base_url,
                session_id,
                block_id,
                &remote_wal_path,
                MAX_OPENCODE_REX_WAL_BYTES,
                false,
                None,
            )
            .await
        {
            Ok((actual_wal_size, truncated, wal_bytes)) if !truncated => {
                let wal_len = actual_wal_size.max(wal_bytes.len() as u64);
                let wal_shrank = state.last_wal_size > 0 && wal_len < state.last_wal_size;
                if wal_len == 0 {
                    let _ = std::fs::remove_file(&local_wal);
                    let _ = std::fs::remove_file(&local_shm);
                } else {
                    let tmp = mirror_dir.join(format!("{wal_filename}.tmp"));
                    std::fs::write(&tmp, &wal_bytes)?;
                    std::fs::rename(&tmp, &local_wal)?;
                    let _ = std::fs::remove_file(&local_shm);
                }
                state.last_wal_size = wal_len;
                // If the remote WAL was truncated/checkpointed while we kept an older base DB,
                // refresh the base DB now so the mirror stays consistent with the new WAL salt.
                if wal_shrank && !base_db_updated {
                    if let Ok((actual_db_size, db_trunc, db_bytes)) = fs
                        .download_file(
                            host_id,
                            base_url,
                            session_id,
                            block_id,
                            remote_db_path,
                            MAX_OPENCODE_REX_DB_BYTES,
                            false,
                            None,
                        )
                        .await
                    {
                        if !db_trunc && !db_bytes.is_empty() {
                            let tmp = mirror_dir.join(format!("{db_filename}.tmp"));
                            if std::fs::write(&tmp, &db_bytes).is_ok()
                                && std::fs::rename(&tmp, &local_db).is_ok()
                            {
                                let _ = std::fs::remove_file(&local_shm);
                                state.last_db_size = actual_db_size.max(db_bytes.len() as u64);
                            }
                        }
                    }
                }
            }
            Ok(_) => {
                let _ = std::fs::remove_file(&local_wal);
                let _ = std::fs::remove_file(&local_shm);
                state.last_wal_size = 0;
            }
            Err(err) => {
                log::debug!("SQLite WAL download skipped ({remote_wal_path}): {err:#}");
            }
        }
    } else if !wal_present {
        let _ = std::fs::remove_file(&local_wal);
        let _ = std::fs::remove_file(&local_shm);
        state.last_wal_size = 0;
    }

    state.last_synced = Instant::now();
    Ok(local_db)
}

async fn fetch_rex_ws_opencode_session(
    fs: &crate::rex::fs::RexFsPool,
    host_id: &str,
    base_url: &str,
    session_id: &str,
    block_id: &str,
    remote_db_path: &str,
    oc_session_id: &str,
) -> Result<String> {
    let remote_dir = remote_parent_dir(remote_db_path);
    let local_db = sync_rex_ws_opencode_db(
        fs,
        host_id,
        base_url,
        session_id,
        block_id,
        &remote_dir,
        remote_db_path,
        None,
        false,
    )
    .await?;

    let db_str = local_db.to_string_lossy().into_owned();
    let sid_owned = oc_session_id.to_string();
    let first_try = tokio::task::spawn_blocking(move || {
        read_opencode_session_jsonl_in_db(&db_str, &sid_owned, true)
    })
    .await
    .map_err(|e| anyhow!("OpenCode Rex WS SQLite read task failed: {e}"))?;

    if let Ok(ref jsonl) = first_try {
        if !jsonl.trim().is_empty() {
            return first_try;
        }
    }

    // Retry once with a full DB re-sync in case remote SQLite checkpointed between polls.
    let fresh_db = sync_rex_ws_opencode_db(
        fs,
        host_id,
        base_url,
        session_id,
        block_id,
        &remote_dir,
        remote_db_path,
        None,
        true,
    )
    .await?;
    let db_str = fresh_db.to_string_lossy().into_owned();
    let sid_owned = oc_session_id.to_string();
    tokio::task::spawn_blocking(move || {
        read_opencode_session_jsonl_in_db(&db_str, &sid_owned, true)
    })
    .await
    .map_err(|e| anyhow!("OpenCode Rex WS SQLite retry read task failed: {e}"))?
}

const FETCH_OPENCODE_SESSION_SH: &str = r##"
PY="$(command -v python3 || command -v python)"
[ -n "$PY" ] || exit 127
"$PY" - "$1" "$2" <<'PYEOF'
import json, os, sqlite3, sys

db_path = os.path.expanduser(sys.argv[1])
sid = sys.argv[2]
if not os.path.isfile(db_path):
    sys.exit(0)

con = sqlite3.connect(f"file:{db_path}?mode=ro", uri=True, timeout=2.0)
cur = con.cursor()
tables = {r[0] for r in cur.execute("SELECT name FROM sqlite_master WHERE type='table'").fetchall()}

def parse_json_safe(raw):
    if not raw:
        return {}
    if isinstance(raw, (dict, list)):
        return raw
    try:
        return json.loads(raw)
    except Exception:
        return {}

todos = []
if "todo" in tables:
    try:
        for content, status, priority in cur.execute(
            "SELECT content, status, priority FROM todo WHERE session_id=? ORDER BY position ASC",
            (sid,),
        ).fetchall():
            todos.append({"content": content, "status": status, "priority": priority})
    except Exception:
        pass

out_lines = []

def emit_v2():
    if "session_v2" not in tables:
        return False
    row = cur.execute(
        "SELECT id, title, directory, agent, model, cost FROM session_v2 WHERE id=?",
        (sid,),
    ).fetchone()
    if not row:
        return False
    s_id, title, directory, agent, model_raw, cost = row
    out_lines.append(json.dumps({
        "type": "opencode_session",
        "id": s_id,
        "title": title or "",
        "directory": directory or "",
        "agent": agent or "",
        "model": parse_json_safe(model_raw) if (model_raw and str(model_raw).strip().startswith("{")) else (model_raw or ""),
        "cost": float(cost or 0.0),
        "todos": todos,
    }, ensure_ascii=False))

    parts_by_msg = {}
    if "session_part" in tables:
        for mid, pdata in cur.execute(
            "SELECT message_id, data FROM session_part WHERE session_id=? ORDER BY message_id ASC, ordinal ASC",
            (sid,),
        ).fetchall():
            parts_by_msg.setdefault(mid, []).append(parse_json_safe(pdata))

    if "session_message" in tables:
        msgs = cur.execute(
            "SELECT id, type, time_created, data FROM session_message "
            "WHERE session_id=? AND type IN ('user', 'assistant') "
            "ORDER BY seq ASC",
            (sid,),
        ).fetchall()
        if len(msgs) > 600:
            msgs = msgs[-600:]
        for mid, mtype, tcreated, mdata in msgs:
            out_lines.append(json.dumps({
                "type": "opencode_message",
                "id": mid,
                "role": mtype,
                "time_created": int(tcreated or 0),
                "data": parse_json_safe(mdata),
                "parts": parts_by_msg.get(mid, []),
            }, ensure_ascii=False))
    return True

def emit_v1():
    if "session" not in tables:
        return False
    row = cur.execute(
        "SELECT id, title, directory, agent, model, cost FROM session WHERE id=?",
        (sid,),
    ).fetchone()
    if not row:
        return False
    s_id, title, directory, agent, model_raw, cost = row
    out_lines.append(json.dumps({
        "type": "opencode_session",
        "id": s_id,
        "title": title or "",
        "directory": directory or "",
        "agent": agent or "",
        "model": parse_json_safe(model_raw) if (model_raw and str(model_raw).strip().startswith("{")) else (model_raw or ""),
        "cost": float(cost or 0.0),
        "todos": todos,
    }, ensure_ascii=False))

    parts_by_msg = {}
    if "part" in tables:
        for mid, pdata in cur.execute(
            "SELECT message_id, data FROM part WHERE session_id=? ORDER BY time_created ASC, id ASC",
            (sid,),
        ).fetchall():
            parts_by_msg.setdefault(mid, []).append(parse_json_safe(pdata))

    if "message" in tables:
        msgs = cur.execute(
            "SELECT id, time_created, data FROM message WHERE session_id=? ORDER BY time_created ASC, id ASC",
            (sid,),
        ).fetchall()
        if len(msgs) > 600:
            msgs = msgs[-600:]
        for mid, tcreated, mdata in msgs:
            d = parse_json_safe(mdata)
            role = d.get("role") or ""
            if role in ("user", "assistant"):
                out_lines.append(json.dumps({
                    "type": "opencode_message",
                    "id": mid,
                    "role": role,
                    "time_created": int(tcreated or 0),
                    "data": d,
                    "parts": parts_by_msg.get(mid, []),
                }, ensure_ascii=False))
    return True

if not emit_v2():
    emit_v1()
con.close()
sys.stdout.write("\n".join(out_lines))
PYEOF
"##;

async fn fetch_remote_windows_opencode_session(
    backend: &Arc<Backend>,
    host_id: &str,
    db_path: &str,
    session_id: &str,
) -> Result<String> {
    let db_ps = ps_single_quote(db_path);
    let sid_ps = ps_single_quote(session_id);
    let script = format!(
        r#"$OutputEncoding = [Console]::OutputEncoding = [System.Text.Encoding]::UTF8
$ErrorActionPreference = 'SilentlyContinue'
$db = {db_ps}
$sid = {sid_ps}
$pyCmd = Get-Command python -ErrorAction SilentlyContinue
if (-not $pyCmd) {{ $pyCmd = Get-Command py -ErrorAction SilentlyContinue }}
if ($pyCmd -and (Test-Path $db)) {{
  $pyCode = @'
import json, sqlite3, sys
db, sid = sys.argv[1], sys.argv[2]
con = sqlite3.connect('file:' + db + '?mode=ro', uri=True, timeout=2.0)
cur = con.cursor()
ts = {{r[0] for r in cur.execute("SELECT name FROM sqlite_master WHERE type='table'").fetchall()}}
def pj(x):
    if not x: return {{}}
    try: return json.loads(x)
    except Exception: return {{}}
todos = []
if 'todo' in ts:
    try:
        todos = [{{'content':c,'status':s,'priority':p}} for c,s,p in cur.execute("SELECT content,status,priority FROM todo WHERE session_id=? ORDER BY position ASC",(sid,)).fetchall()]
    except Exception: pass
out = []
row = cur.execute("SELECT id,title,directory,agent,model,cost FROM session_v2 WHERE id=?",(sid,)).fetchone() if 'session_v2' in ts else None
if row:
    s_id,title,directory,agent,mraw,cost = row
    out.append(json.dumps({{'type':'opencode_session','id':s_id,'title':title or '','directory':directory or '','agent':agent or '','model':pj(mraw) if (mraw and str(mraw).strip().startswith('{{')) else (mraw or ''),'cost':float(cost or 0.0),'todos':todos}}, ensure_ascii=False))
    pm = {{}}
    if 'session_part' in ts:
        for mid, pd in cur.execute("SELECT message_id, data FROM session_part WHERE session_id=? ORDER BY message_id ASC, ordinal ASC",(sid,)).fetchall():
            pm.setdefault(mid, []).append(pj(pd))
    if 'session_message' in ts:
        msgs = cur.execute("SELECT id,type,time_created,data FROM session_message WHERE session_id=? AND type IN ('user','assistant') ORDER BY seq ASC",(sid,)).fetchall()[-600:]
        for mid, mt, tc, md in msgs:
            out.append(json.dumps({{'type':'opencode_message','id':mid,'role':mt,'time_created':int(tc or 0),'data':pj(md),'parts':pm.get(mid,[])}}, ensure_ascii=False))
elif 'session' in ts:
    row = cur.execute("SELECT id,title,directory,agent,model,cost FROM session WHERE id=?",(sid,)).fetchone()
    if row:
        s_id,title,directory,agent,mraw,cost = row
        out.append(json.dumps({{'type':'opencode_session','id':s_id,'title':title or '','directory':directory or '','agent':agent or '','model':pj(mraw) if (mraw and str(mraw).strip().startswith('{{')) else (mraw or ''),'cost':float(cost or 0.0),'todos':todos}}, ensure_ascii=False))
        pm = {{}}
        if 'part' in ts:
            for mid, pd in cur.execute("SELECT message_id, data FROM part WHERE session_id=? ORDER BY time_created ASC, id ASC",(sid,)).fetchall():
                pm.setdefault(mid, []).append(pj(pd))
        if 'message' in ts:
            msgs = cur.execute("SELECT id,time_created,data FROM message WHERE session_id=? ORDER BY time_created ASC, id ASC",(sid,)).fetchall()[-600:]
            for mid, tc, md in msgs:
                d = pj(md)
                if d.get('role') in ('user','assistant'):
                    out.append(json.dumps({{'type':'opencode_message','id':mid,'role':d.get('role'),'time_created':int(tc or 0),'data':d,'parts':pm.get(mid,[])}}, ensure_ascii=False))
con.close()
sys.stdout.write("\n".join(out))
'@
  & $pyCmd.Source -c $pyCode $db $sid
}} else {{
  opencode session export $sid 2>$null
}}
"#
    );
    let (code, stdout) = backend
        .exec_host_powershell(host_id, &script, 14, MAX_CHUNK_BYTES * 2)
        .await?;
    if code != 0 && stdout.is_empty() {
        return Err(anyhow!(
            "Remote Windows OpenCode session fetch failed (exit {code})"
        ));
    }
    Ok(String::from_utf8_lossy(&stdout).into_owned())
}

#[cfg(not(any(target_os = "ios", target_os = "android")))]
fn local_opencode_db_paths(home: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    if let Ok(xdg) = std::env::var("XDG_DATA_HOME") {
        let t = xdg.trim();
        if !t.is_empty() {
            out.push(std::path::PathBuf::from(t).join("opencode").join("opencode.db"));
        }
    }
    out.push(
        home.join(".local")
            .join("share")
            .join("opencode")
            .join("opencode.db"),
    );
    #[cfg(windows)]
    {
        if let Ok(local_app) = std::env::var("LOCALAPPDATA") {
            let t = local_app.trim();
            if !t.is_empty() {
                out.push(std::path::PathBuf::from(t).join("opencode").join("opencode.db"));
            }
        }
        if let Ok(app_data) = std::env::var("APPDATA") {
            let t = app_data.trim();
            if !t.is_empty() {
                out.push(std::path::PathBuf::from(t).join("opencode").join("opencode.db"));
            }
        }
    }
    let mut seen = HashSet::new();
    out.into_iter()
        .filter(|p| p.is_file() && seen.insert(p.clone()))
        .collect()
}

fn sqlite_table_exists(conn: &rusqlite::Connection, table: &str) -> bool {
    conn.query_row(
        "SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1 LIMIT 1",
        [table],
        |_| Ok(()),
    )
    .is_ok()
}

fn open_opencode_sqlite_conn(
    db_path: &std::path::Path,
    read_write_for_wal: bool,
) -> Result<rusqlite::Connection> {
    use rusqlite::{config::DbConfig, Connection, OpenFlags};

    let flags = if read_write_for_wal {
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX
    } else {
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX
    };
    let conn = Connection::open_with_flags(db_path, flags)
        .with_context(|| format!("Failed to open OpenCode DB at {}", db_path.display()))?;
    let _ = conn.busy_timeout(Duration::from_millis(1500));
    if read_write_for_wal {
        // Keep the cached base DB byte-for-byte identical to the remote host so future WAL-only
        // syncs never hit a WAL salt mismatch after our connection closes.
        let _ = conn.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true);
        let _ = conn.pragma_update(None, "query_only", true);
        let _ = conn.pragma_update(None, "wal_autocheckpoint", 0);
    }
    Ok(conn)
}

fn discover_opencode_sessions_in_db(
    local_db_path: &std::path::Path,
    virtual_db_key: &str,
    target_cwd: &str,
    read_write_for_wal: bool,
    include_tail_text: bool,
) -> Vec<(AgentSessionCandidate, i32, String)> {
    let Ok(conn) = open_opencode_sqlite_conn(local_db_path, read_write_for_wal) else {
        return Vec::new();
    };

    let table = if sqlite_table_exists(&conn, "session_v2") {
        let cnt: i64 = conn
            .query_row("SELECT count(*) FROM session_v2", [], |r| r.get(0))
            .unwrap_or(0);
        if cnt > 0 {
            Some("session_v2")
        } else if sqlite_table_exists(&conn, "session") {
            Some("session")
        } else {
            None
        }
    } else if sqlite_table_exists(&conn, "session") {
        Some("session")
    } else {
        None
    };
    let Some(tbl) = table else {
        return Vec::new();
    };

    let sql = format!(
        "SELECT id, COALESCE(title, ''), COALESCE(directory, ''), \
         COALESCE(time_updated, 0), COALESCE(tokens_input, 0) + COALESCE(tokens_output, 0) \
         FROM {tbl} \
         WHERE parent_id IS NULL AND time_archived IS NULL \
         ORDER BY time_updated DESC LIMIT 30"
    );
    let Ok(mut stmt) = conn.prepare(&sql) else {
        return Vec::new();
    };
    let Ok(rows) = stmt.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, i64>(3)?,
            row.get::<_, i64>(4)?,
        ))
    }) else {
        return Vec::new();
    };

    let mut out = Vec::new();
    let mut seen_ids = HashSet::new();
    for row in rows.flatten() {
        let (sid, raw_title, raw_dir, time_updated, toks) = row;
        if sid.is_empty() || !seen_ids.insert(sid.clone()) {
            continue;
        }
        let title = first_line_clean(&raw_title, 64);
        let cand_cwd = if raw_dir.trim().is_empty() {
            None
        } else {
            Some(raw_dir)
        };
        let cwd_rank = cwd_match_rank(cand_cwd.as_deref(), target_cwd);
        let tail_lower = if include_tail_text {
            read_opencode_tail_text_on_conn(&conn, &sid)
        } else {
            String::new()
        };
        out.push((
            AgentSessionCandidate {
                id: sid.clone(),
                agent: AgentKind::OpenCode,
                path: format!("opencode://{virtual_db_key}#{sid}"),
                title: if title.is_empty() {
                    "OpenCode".into()
                } else {
                    title
                },
                cwd: cand_cwd,
                modified_ms: time_updated.max(0) as u64,
                file_bytes: toks.max(1) as u64,
                cwd_match: cwd_rank > 0,
                fingerprint_hits: 0,
                exact_match: false,
            },
            cwd_rank,
            tail_lower,
        ));
    }
    out
}

#[cfg(not(any(target_os = "ios", target_os = "android")))]
fn discover_local_opencode_sessions(
    home: &std::path::Path,
    target_cwd: &str,
) -> Vec<(AgentSessionCandidate, i32)> {
    let mut out = Vec::new();
    let mut seen_ids = HashSet::new();
    for db_path in local_opencode_db_paths(home) {
        let db_str = db_path.to_string_lossy().into_owned();
        for (cand, cwd_rank, _) in
            discover_opencode_sessions_in_db(&db_path, &db_str, target_cwd, false, false)
        {
            if seen_ids.insert(cand.id.clone()) {
                out.push((cand, cwd_rank));
            }
        }
    }
    out
}

fn read_opencode_tail_text_on_conn(conn: &rusqlite::Connection, session_id: &str) -> String {
    let mut chunks = Vec::new();

    if sqlite_table_exists(conn, "session_part") {
        if let Ok(mut stmt) = conn.prepare(
            "SELECT data FROM session_part WHERE session_id=?1 ORDER BY time_created DESC LIMIT 30",
        ) {
            if let Ok(rows) = stmt.query_map([session_id], |r| r.get::<_, String>(0)) {
                for raw in rows.flatten() {
                    if let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw) {
                        collect_json_strings(&v, &mut chunks, 0);
                    }
                }
            }
        }
    }
    if chunks.is_empty() && sqlite_table_exists(conn, "part") {
        if let Ok(mut stmt) = conn.prepare(
            "SELECT data FROM part WHERE session_id=?1 ORDER BY time_created DESC LIMIT 30",
        ) {
            if let Ok(rows) = stmt.query_map([session_id], |r| r.get::<_, String>(0)) {
                for raw in rows.flatten() {
                    if let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw) {
                        collect_json_strings(&v, &mut chunks, 0);
                    }
                }
            }
        }
    }
    chunks
        .join(" ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase()
}

#[cfg(not(any(target_os = "ios", target_os = "android")))]
fn read_local_opencode_tail_text(db_path: &str, session_id: &str) -> String {
    let Ok(conn) = open_opencode_sqlite_conn(std::path::Path::new(db_path), false) else {
        return String::new();
    };
    read_opencode_tail_text_on_conn(&conn, session_id)
}

#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub(crate) fn read_local_opencode_session_jsonl(db_path: &str, session_id: &str) -> Result<String> {
    read_opencode_session_jsonl_in_db(db_path, session_id, false)
}

pub(crate) fn read_opencode_session_jsonl_in_db(
    db_path: &str,
    session_id: &str,
    read_write_for_wal: bool,
) -> Result<String> {
    let conn = open_opencode_sqlite_conn(std::path::Path::new(db_path), read_write_for_wal)?;

    let parse_json_or_obj = |raw: &str| -> serde_json::Value {
        serde_json::from_str(raw).unwrap_or_else(|_| serde_json::json!({}))
    };

    let mut todos: Vec<serde_json::Value> = Vec::new();
    if sqlite_table_exists(&conn, "todo") {
        if let Ok(mut stmt) = conn.prepare(
            "SELECT content, status, priority FROM todo WHERE session_id=?1 ORDER BY position ASC",
        ) {
            if let Ok(rows) = stmt.query_map([session_id], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            }) {
                for (content, status, priority) in rows.flatten() {
                    todos.push(serde_json::json!({
                        "content": content,
                        "status": status,
                        "priority": priority,
                    }));
                }
            }
        }
    }

    let mut lines: Vec<String> = Vec::new();

    // Try v2 (`session_v2` / `session_message` / `session_part`) first
    let v2_row: Option<(String, String, String, String, String, f64)> =
        if sqlite_table_exists(&conn, "session_v2") {
            conn.query_row(
                "SELECT id, COALESCE(title, ''), COALESCE(directory, ''), \
                 COALESCE(agent, ''), COALESCE(model, ''), COALESCE(cost, 0.0) \
                 FROM session_v2 WHERE id=?1",
                [session_id],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                    ))
                },
            )
            .ok()
        } else {
            None
        };

    if let Some((sid, title, directory, agent, model_raw, cost)) = v2_row {
        let model_val = if model_raw.trim().starts_with('{') {
            parse_json_or_obj(&model_raw)
        } else {
            serde_json::Value::String(model_raw)
        };
        lines.push(
            serde_json::json!({
                "type": "opencode_session",
                "id": sid,
                "title": title,
                "directory": directory,
                "agent": agent,
                "model": model_val,
                "cost": cost,
                "todos": todos,
            })
            .to_string(),
        );

        let mut parts_by_msg: HashMap<String, Vec<serde_json::Value>> = HashMap::new();
        if sqlite_table_exists(&conn, "session_part") {
            let mut stmt = conn.prepare(
                "SELECT message_id, data FROM session_part \
                 WHERE session_id=?1 ORDER BY message_id ASC, ordinal ASC",
            )?;
            let rows = stmt.query_map([session_id], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })?;
            for (mid, pdata) in rows.flatten() {
                parts_by_msg
                    .entry(mid)
                    .or_default()
                    .push(parse_json_or_obj(&pdata));
            }
        }

        if sqlite_table_exists(&conn, "session_message") {
            let mut stmt = conn.prepare(
                "SELECT id, type, COALESCE(time_created, 0), data FROM session_message \
                 WHERE session_id=?1 AND type IN ('user', 'assistant') \
                 ORDER BY seq ASC",
            )?;
            let all_msgs: Vec<(String, String, i64, String)> = stmt
                .query_map([session_id], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
                })?
                .flatten()
                .collect();
            let start = all_msgs.len().saturating_sub(600);
            for (mid, role, tcreated, mdata) in &all_msgs[start..] {
                let parts = parts_by_msg.remove(mid).unwrap_or_default();
                lines.push(
                    serde_json::json!({
                        "type": "opencode_message",
                        "id": mid,
                        "role": role,
                        "time_created": (*tcreated).max(0) as u64,
                        "data": parse_json_or_obj(mdata),
                        "parts": parts,
                    })
                    .to_string(),
                );
            }
        }
        return Ok(lines.join("\n"));
    }

    // Fallback: legacy v1 (`session` / `message` / `part`)
    if sqlite_table_exists(&conn, "session") {
        if let Ok((sid, title, directory, agent, model_raw, cost)) = conn.query_row(
            "SELECT id, COALESCE(title, ''), COALESCE(directory, ''), \
             COALESCE(agent, ''), COALESCE(model, ''), COALESCE(cost, 0.0) \
             FROM session WHERE id=?1",
            [session_id],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, f64>(5)?,
                ))
            },
        ) {
            let model_val = if model_raw.trim().starts_with('{') {
                parse_json_or_obj(&model_raw)
            } else {
                serde_json::Value::String(model_raw)
            };
            lines.push(
                serde_json::json!({
                    "type": "opencode_session",
                    "id": sid,
                    "title": title,
                    "directory": directory,
                    "agent": agent,
                    "model": model_val,
                    "cost": cost,
                    "todos": todos,
                })
                .to_string(),
            );

            let mut parts_by_msg: HashMap<String, Vec<serde_json::Value>> = HashMap::new();
            if sqlite_table_exists(&conn, "part") {
                let mut stmt = conn.prepare(
                    "SELECT message_id, data FROM part \
                     WHERE session_id=?1 ORDER BY time_created ASC, id ASC",
                )?;
                let rows = stmt.query_map([session_id], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                })?;
                for (mid, pdata) in rows.flatten() {
                    parts_by_msg
                        .entry(mid)
                        .or_default()
                        .push(parse_json_or_obj(&pdata));
                }
            }

            if sqlite_table_exists(&conn, "message") {
                let mut stmt = conn.prepare(
                    "SELECT id, COALESCE(time_created, 0), data FROM message \
                     WHERE session_id=?1 ORDER BY time_created ASC, id ASC",
                )?;
                let all_msgs: Vec<(String, i64, String)> = stmt
                    .query_map([session_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                    .flatten()
                    .collect();
                let start = all_msgs.len().saturating_sub(600);
                for (mid, tcreated, mdata) in &all_msgs[start..] {
                    let data = parse_json_or_obj(mdata);
                    let role = data
                        .get("role")
                        .and_then(|x| x.as_str())
                        .unwrap_or("")
                        .to_string();
                    if matches!(role.as_str(), "user" | "assistant") {
                        let parts = parts_by_msg.remove(mid).unwrap_or_default();
                        lines.push(
                            serde_json::json!({
                                "type": "opencode_message",
                                "id": mid,
                                "role": role,
                                "time_created": (*tcreated).max(0) as u64,
                                "data": data,
                                "parts": parts,
                            })
                            .to_string(),
                        );
                    }
                }
            }
        }
    }

    Ok(lines.join("\n"))
}

// ============================================================================
// Hermes Agent SQLite (`state.db`) Discovery & Session Reader
// ============================================================================

async fn fetch_hermes_session_jsonl(
    backend: &Arc<Backend>,
    host_id: &str,
    db_path: &str,
    session_id: &str,
) -> Result<String> {
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    if backend.is_local_host(host_id) {
        let db = db_path.to_string();
        let sid = session_id.to_string();
        return tokio::task::spawn_blocking(move || read_local_hermes_session_jsonl(&db, &sid))
            .await
            .map_err(|e| anyhow!("Local Hermes SQLite read task failed: {e}"))?;
    }

    // Direct WebSocket / Tailscale Rex host (ws://, wss://, http://, https://) -> zero SSH!
    if let Some((base_url, sid, bid, true)) = backend.rex_fs_anchor(host_id) {
        return fetch_rex_ws_hermes_session(
            &backend.rex_fs,
            host_id,
            &base_url,
            &sid,
            &bid,
            db_path,
            session_id,
        )
        .await;
    }

    if backend.host_remote_os(host_id) == crate::shells::RemoteOs::Windows
        || looks_like_windows_path(db_path)
    {
        match fetch_remote_windows_hermes_session(backend, host_id, db_path, session_id).await {
            Ok(v) => return Ok(v),
            Err(err) => {
                if let Some((base_url, sid, bid, _)) = backend.rex_fs_anchor(host_id) {
                    return fetch_rex_ws_hermes_session(
                        &backend.rex_fs,
                        host_id,
                        &base_url,
                        &sid,
                        &bid,
                        db_path,
                        session_id,
                    )
                    .await;
                }
                return Err(err);
            }
        }
    }

    let shell_res = backend
        .exec_host_shell(
            host_id,
            FETCH_HERMES_SESSION_SH,
            &[db_path, session_id],
            14,
            MAX_CHUNK_BYTES * 2,
        )
        .await;
    let (code, stdout) = match shell_res {
        Ok(pair) => pair,
        Err(err) => {
            if let Some((base_url, sid, bid, _)) = backend.rex_fs_anchor(host_id) {
                return fetch_rex_ws_hermes_session(
                    &backend.rex_fs,
                    host_id,
                    &base_url,
                    &sid,
                    &bid,
                    db_path,
                    session_id,
                )
                .await;
            }
            return Err(err);
        }
    };
    if code != 0 && stdout.is_empty() {
        return Err(anyhow!(
            "Failed to read Hermes session {session_id} from {db_path} (exit {code})"
        ));
    }
    Ok(String::from_utf8_lossy(&stdout).into_owned())
}

async fn fetch_rex_ws_hermes_session(
    fs: &crate::rex::fs::RexFsPool,
    host_id: &str,
    base_url: &str,
    session_id: &str,
    block_id: &str,
    remote_db_path: &str,
    hm_session_id: &str,
) -> Result<String> {
    let remote_dir = remote_parent_dir(remote_db_path);
    let db_filename = remote_db_path
        .rsplit(['/', '\\'])
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or("state.db");
    let local_db = sync_rex_ws_sqlite_db(
        fs,
        host_id,
        base_url,
        session_id,
        block_id,
        &remote_dir,
        remote_db_path,
        db_filename,
        None,
        false,
    )
    .await?;

    let db_str = local_db.to_string_lossy().into_owned();
    let sid_owned = hm_session_id.to_string();
    let first_try = tokio::task::spawn_blocking(move || {
        read_hermes_session_jsonl_in_db(&db_str, &sid_owned, true)
    })
    .await
    .map_err(|e| anyhow!("Hermes Rex WS SQLite read task failed: {e}"))?;

    if let Ok(ref jsonl) = first_try {
        if !jsonl.trim().is_empty() {
            return first_try;
        }
    }

    let fresh_db = sync_rex_ws_sqlite_db(
        fs,
        host_id,
        base_url,
        session_id,
        block_id,
        &remote_dir,
        remote_db_path,
        db_filename,
        None,
        true,
    )
    .await?;
    let db_str = fresh_db.to_string_lossy().into_owned();
    let sid_owned = hm_session_id.to_string();
    tokio::task::spawn_blocking(move || {
        read_hermes_session_jsonl_in_db(&db_str, &sid_owned, true)
    })
    .await
    .map_err(|e| anyhow!("Hermes Rex WS SQLite retry read task failed: {e}"))?
}

const FETCH_HERMES_SESSION_SH: &str = r##"
PY="$(command -v python3 || command -v python)"
[ -n "$PY" ] || exit 127
"$PY" - "$1" "$2" <<'PYEOF'
import json, os, sqlite3, sys

db_path = os.path.expanduser(sys.argv[1])
sid = sys.argv[2]
if not os.path.isfile(db_path):
    sys.exit(0)

con = sqlite3.connect(f"file:{db_path}?mode=ro", uri=True, timeout=2.0)
cur = con.cursor()
tables = {r[0] for r in cur.execute("SELECT name FROM sqlite_master WHERE type='table'").fetchall()}
if "sessions" not in tables:
    con.close()
    sys.exit(0)

scols = {r[1] for r in cur.execute("PRAGMA table_info(sessions)").fetchall()}
def scol(name, default="NULL"):
    return name if name in scols else default

row = cur.execute(
    f"SELECT id, {scol('title')}, {scol('display_name')}, {scol('cwd')}, {scol('model')}, "
    f"{scol('model_config')}, COALESCE({scol('input_tokens','0')},0), COALESCE({scol('output_tokens','0')},0), "
    f"COALESCE({scol('cache_read_tokens','0')},0), COALESCE({scol('cache_write_tokens','0')},0), "
    f"COALESCE({scol('reasoning_tokens','0')},0), {scol('actual_cost_usd')}, {scol('estimated_cost_usd')} "
    f"FROM sessions WHERE id=?",
    (sid,),
).fetchone()
if row:
    print(json.dumps({
        "type": "hermes_session",
        "id": row[0],
        "title": row[1] or "",
        "display_name": row[2] or "",
        "cwd": row[3] or "",
        "model": row[4] or "",
        "model_config": row[5] or "",
        "input_tokens": int(row[6] or 0),
        "output_tokens": int(row[7] or 0),
        "cache_read_tokens": int(row[8] or 0),
        "cache_write_tokens": int(row[9] or 0),
        "reasoning_tokens": int(row[10] or 0),
        "actual_cost_usd": row[11],
        "estimated_cost_usd": row[12],
    }, ensure_ascii=False))

if "messages" in tables:
    mcols = {r[1] for r in cur.execute("PRAGMA table_info(messages)").fetchall()}
    def mcol(name, default="NULL"):
        return name if name in mcols else default
    where_active = "AND active = 1" if "active" in mcols else ""
    msgs = cur.execute(
        f"SELECT id, role, COALESCE(content,''), {mcol('tool_calls')}, {mcol('tool_call_id')}, "
        f"{mcol('tool_name')}, COALESCE(timestamp,0), {mcol('reasoning')}, {mcol('reasoning_content')} "
        f"FROM messages WHERE session_id=? {where_active} ORDER BY id ASC",
        (sid,),
    ).fetchall()
    for mid, role, content, tcs, tcid, tname, ts, reas, reas_c in msgs[-600:]:
        if role not in ("user", "assistant", "tool"):
            continue
        print(json.dumps({
            "type": "hermes_message",
            "id": mid,
            "role": role,
            "content": content,
            "tool_calls": tcs,
            "tool_call_id": tcid,
            "tool_name": tname,
            "timestamp": ts,
            "reasoning": reas,
            "reasoning_content": reas_c,
        }, ensure_ascii=False))

con.close()
PYEOF
"##;

async fn fetch_remote_windows_hermes_session(
    backend: &Arc<Backend>,
    host_id: &str,
    db_path: &str,
    session_id: &str,
) -> Result<String> {
    let db_q = ps_single_quote(db_path);
    let sid_q = ps_single_quote(session_id);
    let script = format!(
        r#"$ErrorActionPreference='SilentlyContinue'
$db = {db_q}
$sid = {sid_q}
$py = Get-Command python -ErrorAction SilentlyContinue
if (-not $py) {{ $py = Get-Command py -ErrorAction SilentlyContinue }}
if (-not $py) {{ exit 127 }}
$code = @'
import json, os, sqlite3, sys
db_path = os.path.expanduser(sys.argv[1])
sid = sys.argv[2]
if not os.path.isfile(db_path): sys.exit(0)
con = sqlite3.connect(f"file:{{db_path}}?mode=ro", uri=True, timeout=2.0)
cur = con.cursor()
ts = {{r[0] for r in cur.execute("SELECT name FROM sqlite_master WHERE type='table'").fetchall()}}
if "sessions" not in ts: con.close(); sys.exit(0)
sc = {{r[1] for r in cur.execute("PRAGMA table_info(sessions)").fetchall()}}
scol = lambda n, d="NULL": n if n in sc else d
r = cur.execute(f"SELECT id,{{scol('title')}},{{scol('display_name')}},{{scol('cwd')}},{{scol('model')}},{{scol('model_config')}},COALESCE({{scol('input_tokens','0')}},0),COALESCE({{scol('output_tokens','0')}},0),COALESCE({{scol('cache_read_tokens','0')}},0),COALESCE({{scol('cache_write_tokens','0')}},0),COALESCE({{scol('reasoning_tokens','0')}},0),{{scol('actual_cost_usd')}},{{scol('estimated_cost_usd')}} FROM sessions WHERE id=?", (sid,)).fetchone()
if r:
    print(json.dumps({{"type":"hermes_session","id":r[0],"title":r[1] or "","display_name":r[2] or "","cwd":r[3] or "","model":r[4] or "","model_config":r[5] or "","input_tokens":int(r[6] or 0),"output_tokens":int(r[7] or 0),"cache_read_tokens":int(r[8] or 0),"cache_write_tokens":int(r[9] or 0),"reasoning_tokens":int(r[10] or 0),"actual_cost_usd":r[11],"estimated_cost_usd":r[12]}}, ensure_ascii=False))
if "messages" in ts:
    mc = {{r[1] for r in cur.execute("PRAGMA table_info(messages)").fetchall()}}
    mcol = lambda n, d="NULL": n if n in mc else d
    wa = "AND active = 1" if "active" in mc else ""
    ms = cur.execute(f"SELECT id,role,COALESCE(content,''),{{mcol('tool_calls')}},{{mcol('tool_call_id')}},{{mcol('tool_name')}},COALESCE(timestamp,0),{{mcol('reasoning')}},{{mcol('reasoning_content')}} FROM messages WHERE session_id=? {{wa}} ORDER BY id ASC", (sid,)).fetchall()
    for mid,role,content,tcs,tcid,tname,t,reas,rc in ms[-600:]:
        if role in ("user","assistant","tool"):
            print(json.dumps({{"type":"hermes_message","id":mid,"role":role,"content":content,"tool_calls":tcs,"tool_call_id":tcid,"tool_name":tname,"timestamp":t,"reasoning":reas,"reasoning_content":rc}}, ensure_ascii=False))
con.close()
'@
& $py.Source -c $code $db $sid
"#
    );
    let (code, stdout) = backend
        .exec_host_powershell(host_id, &script, 14, MAX_CHUNK_BYTES * 2)
        .await?;
    if code != 0 && stdout.is_empty() {
        return Err(anyhow!(
            "Failed to read remote Windows Hermes session {session_id} (exit {code})"
        ));
    }
    Ok(String::from_utf8_lossy(&stdout).into_owned())
}

#[cfg(not(any(target_os = "ios", target_os = "android")))]
fn local_hermes_db_paths(home: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    if let Ok(hm_home) = std::env::var("HERMES_HOME") {
        let t = hm_home.trim();
        if !t.is_empty() {
            out.push(std::path::PathBuf::from(t).join("state.db"));
        }
    }
    let default_dir = home.join(".hermes");
    out.push(default_dir.join("state.db"));
    let profiles_dir = default_dir.join("profiles");
    if let Ok(entries) = std::fs::read_dir(&profiles_dir) {
        for entry in entries.flatten() {
            let candidate = entry.path().join("state.db");
            if candidate.is_file() {
                out.push(candidate);
            }
        }
    }
    let mut seen = HashSet::new();
    out.into_iter()
        .filter(|p| p.is_file() && seen.insert(p.clone()))
        .collect()
}

fn sqlite_table_columns(conn: &rusqlite::Connection, table: &str) -> HashSet<String> {
    let sql = format!("PRAGMA table_info({table})");
    let Ok(mut stmt) = conn.prepare(&sql) else {
        return HashSet::new();
    };
    let Ok(rows) = stmt.query_map([], |r| r.get::<_, String>(1)) else {
        return HashSet::new();
    };
    rows.flatten().collect()
}

fn hermes_ts_to_ms(raw: f64) -> u64 {
    if !raw.is_finite() || raw <= 0.0 {
        0
    } else if raw > 1e12 {
        raw as u64
    } else {
        (raw * 1000.0) as u64
    }
}

fn discover_hermes_sessions_in_db(
    local_db_path: &std::path::Path,
    virtual_db_key: &str,
    target_cwd: &str,
    read_write_for_wal: bool,
    include_tail_text: bool,
) -> Vec<(AgentSessionCandidate, i32, i64, String)> {
    let Ok(conn) = open_opencode_sqlite_conn(local_db_path, read_write_for_wal) else {
        return Vec::new();
    };
    if !sqlite_table_exists(&conn, "sessions") {
        return Vec::new();
    }
    let cols = sqlite_table_columns(&conn, "sessions");
    let sel_title = if cols.contains("display_name") {
        "COALESCE(title, display_name, '')"
    } else {
        "COALESCE(title, '')"
    };
    let sel_cwd = if cols.contains("cwd") {
        "COALESCE(cwd, '')"
    } else {
        "''"
    };
    let sel_mc = if cols.contains("model_config") {
        "COALESCE(model_config, '')"
    } else {
        "''"
    };
    let sel_ts = if cols.contains("last_activity_at") {
        "COALESCE(last_activity_at, ended_at, started_at, 0.0)"
    } else {
        "COALESCE(ended_at, started_at, 0.0)"
    };
    let sel_src = if cols.contains("source") {
        "COALESCE(source, '')"
    } else {
        "''"
    };
    let sel_active = if cols.contains("ended_at") {
        "CASE WHEN ended_at IS NULL THEN 1 ELSE 0 END"
    } else {
        "0"
    };
    let where_arch = if cols.contains("archived") {
        "WHERE COALESCE(archived, 0) = 0"
    } else {
        ""
    };
    let sql = format!(
        "SELECT id, {sel_title}, {sel_cwd}, {sel_mc}, {sel_ts}, \
         COALESCE(input_tokens, 0) + COALESCE(output_tokens, 0), {sel_src}, {sel_active} \
         FROM sessions {where_arch} ORDER BY {sel_ts} DESC LIMIT 30"
    );
    let Ok(mut stmt) = conn.prepare(&sql) else {
        return Vec::new();
    };
    let Ok(rows) = stmt.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, String>(3)?,
            row.get::<_, f64>(4)?,
            row.get::<_, i64>(5)?,
            row.get::<_, String>(6)?,
            row.get::<_, i64>(7)?,
        ))
    }) else {
        return Vec::new();
    };

    let mut out = Vec::new();
    let mut seen_ids = HashSet::new();
    for row in rows.flatten() {
        let (sid, raw_title, raw_cwd, raw_mc, ts_raw, toks, source, is_open) = row;
        if sid.is_empty() || !seen_ids.insert(sid.clone()) {
            continue;
        }
        let title = first_line_clean(&raw_title, 64);
        let cand_cwd = if !raw_cwd.trim().is_empty() {
            Some(raw_cwd.trim().to_string())
        } else if !raw_mc.trim().is_empty() {
            serde_json::from_str::<serde_json::Value>(&raw_mc)
                .ok()
                .and_then(|v| v.get("cwd").and_then(|x| x.as_str()).map(str::trim).filter(|s| !s.is_empty()).map(String::from))
        } else {
            None
        };
        let cwd_rank = cwd_match_rank(cand_cwd.as_deref(), target_cwd);
        let bonus = if source == "cli" && is_open != 0 {
            160
        } else if source == "cli" {
            60
        } else {
            0
        };
        let tail_lower = if include_tail_text {
            read_hermes_tail_text_on_conn(&conn, &sid)
        } else {
            String::new()
        };
        out.push((
            AgentSessionCandidate {
                id: sid.clone(),
                agent: AgentKind::Hermes,
                path: format!("hermes://{virtual_db_key}#{sid}"),
                title: if title.is_empty() {
                    "Hermes".into()
                } else {
                    title
                },
                cwd: cand_cwd,
                modified_ms: hermes_ts_to_ms(ts_raw),
                file_bytes: toks.max(1) as u64,
                cwd_match: cwd_rank > 0,
                fingerprint_hits: 0,
                exact_match: false,
            },
            cwd_rank,
            bonus,
            tail_lower,
        ));
    }
    out
}

#[cfg(not(any(target_os = "ios", target_os = "android")))]
fn discover_local_hermes_sessions(
    home: &std::path::Path,
    target_cwd: &str,
) -> Vec<(AgentSessionCandidate, i32, i64)> {
    let mut out = Vec::new();
    let mut seen_ids = HashSet::new();
    for db_path in local_hermes_db_paths(home) {
        let db_str = db_path.to_string_lossy().into_owned();
        for (cand, cwd_rank, bonus, _) in
            discover_hermes_sessions_in_db(&db_path, &db_str, target_cwd, false, false)
        {
            if seen_ids.insert(cand.id.clone()) {
                out.push((cand, cwd_rank, bonus));
            }
        }
    }
    out
}

fn read_hermes_tail_text_on_conn(conn: &rusqlite::Connection, session_id: &str) -> String {
    if !sqlite_table_exists(conn, "messages") {
        return String::new();
    }
    let mcols = sqlite_table_columns(conn, "messages");
    let where_active = if mcols.contains("active") {
        "AND active = 1"
    } else {
        ""
    };
    let sql = format!(
        "SELECT COALESCE(content, '') FROM messages \
         WHERE session_id=?1 AND role IN ('user', 'assistant') {where_active} \
         ORDER BY id DESC LIMIT 24"
    );
    let mut chunks = Vec::new();
    if let Ok(mut stmt) = conn.prepare(&sql) {
        if let Ok(rows) = stmt.query_map([session_id], |r| r.get::<_, String>(0)) {
            for raw in rows.flatten() {
                if !raw.trim().is_empty() {
                    chunks.push(raw);
                }
            }
        }
    }
    chunks
        .join(" ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase()
}

#[cfg(not(any(target_os = "ios", target_os = "android")))]
fn read_local_hermes_tail_text(db_path: &str, session_id: &str) -> String {
    let Ok(conn) = open_opencode_sqlite_conn(std::path::Path::new(db_path), false) else {
        return String::new();
    };
    read_hermes_tail_text_on_conn(&conn, session_id)
}

#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub(crate) fn read_local_hermes_session_jsonl(db_path: &str, session_id: &str) -> Result<String> {
    read_hermes_session_jsonl_in_db(db_path, session_id, false)
}

pub(crate) fn read_hermes_session_jsonl_in_db(
    db_path: &str,
    session_id: &str,
    read_write_for_wal: bool,
) -> Result<String> {
    let conn = open_opencode_sqlite_conn(std::path::Path::new(db_path), read_write_for_wal)?;
    if !sqlite_table_exists(&conn, "sessions") {
        return Ok(String::new());
    }

    let mut lines: Vec<String> = Vec::new();
    let scols = sqlite_table_columns(&conn, "sessions");
    let scol = |name: &str, fallback: &str| -> String {
        if scols.contains(name) {
            name.to_string()
        } else {
            fallback.to_string()
        }
    };
    let s_sql = format!(
        "SELECT id, COALESCE({}, ''), COALESCE({}, ''), COALESCE({}, ''), COALESCE({}, ''), \
         COALESCE({}, ''), COALESCE({}, 0), COALESCE({}, 0), COALESCE({}, 0), \
         COALESCE({}, 0), COALESCE({}, 0), {}, {} \
         FROM sessions WHERE id=?1",
        scol("title", "''"),
        scol("display_name", "''"),
        scol("cwd", "''"),
        scol("model", "''"),
        scol("model_config", "''"),
        scol("input_tokens", "0"),
        scol("output_tokens", "0"),
        scol("cache_read_tokens", "0"),
        scol("cache_write_tokens", "0"),
        scol("reasoning_tokens", "0"),
        scol("actual_cost_usd", "NULL"),
        scol("estimated_cost_usd", "NULL"),
    );

    if let Ok(meta) = conn.query_row(&s_sql, [session_id], |r| {
        Ok(serde_json::json!({
            "type": "hermes_session",
            "id": r.get::<_, String>(0)?,
            "title": r.get::<_, String>(1)?,
            "display_name": r.get::<_, String>(2)?,
            "cwd": r.get::<_, String>(3)?,
            "model": r.get::<_, String>(4)?,
            "model_config": r.get::<_, String>(5)?,
            "input_tokens": r.get::<_, i64>(6)?.max(0) as u64,
            "output_tokens": r.get::<_, i64>(7)?.max(0) as u64,
            "cache_read_tokens": r.get::<_, i64>(8)?.max(0) as u64,
            "cache_write_tokens": r.get::<_, i64>(9)?.max(0) as u64,
            "reasoning_tokens": r.get::<_, i64>(10)?.max(0) as u64,
            "actual_cost_usd": r.get::<_, Option<f64>>(11)?,
            "estimated_cost_usd": r.get::<_, Option<f64>>(12)?,
        }))
    }) {
        lines.push(meta.to_string());
    }

    if sqlite_table_exists(&conn, "messages") {
        let mcols = sqlite_table_columns(&conn, "messages");
        let mcol = |name: &str, fallback: &str| -> String {
            if mcols.contains(name) {
                name.to_string()
            } else {
                fallback.to_string()
            }
        };
        let where_active = if mcols.contains("active") {
            "AND active = 1"
        } else {
            ""
        };
        let m_sql = format!(
            "SELECT id, role, COALESCE(content, ''), {}, {}, {}, COALESCE(timestamp, 0.0), {}, {} \
             FROM messages WHERE session_id=?1 {where_active} ORDER BY id ASC",
            mcol("tool_calls", "NULL"),
            mcol("tool_call_id", "NULL"),
            mcol("tool_name", "NULL"),
            mcol("reasoning", "NULL"),
            mcol("reasoning_content", "NULL"),
        );
        if let Ok(mut stmt) = conn.prepare(&m_sql) {
            let all_msgs: Vec<serde_json::Value> = stmt
                .query_map([session_id], |r| {
                    let role = r.get::<_, String>(1)?;
                    Ok(serde_json::json!({
                        "type": "hermes_message",
                        "id": r.get::<_, i64>(0)?,
                        "role": role,
                        "content": r.get::<_, String>(2)?,
                        "tool_calls": r.get::<_, Option<String>>(3)?,
                        "tool_call_id": r.get::<_, Option<String>>(4)?,
                        "tool_name": r.get::<_, Option<String>>(5)?,
                        "timestamp": r.get::<_, f64>(6)?,
                        "reasoning": r.get::<_, Option<String>>(7)?,
                        "reasoning_content": r.get::<_, Option<String>>(8)?,
                    }))
                })?
                .flatten()
                .filter(|v| {
                    matches!(
                        v.get("role").and_then(|x| x.as_str()),
                        Some("user" | "assistant" | "tool")
                    )
                })
                .collect();
            let start = all_msgs.len().saturating_sub(600);
            for msg in &all_msgs[start..] {
                lines.push(msg.to_string());
            }
        }
    }

    Ok(lines.join("\n"))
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
        assert!(
            lin_list[0].path.ends_with("transcript.jsonl"),
            "legacy conv without transcript_full.jsonl should fall back to transcript.jsonl"
        );

        // When transcript_full.jsonl is present alongside compact transcript.jsonl,
        // discovery MUST prefer transcript_full.jsonl (preventing <truncated N bytes>) without duplicates.
        let agy_full_file = agy_dir.join("transcript_full.jsonl");
        std::fs::write(
            &agy_full_file,
            concat!(
                "{\"step_index\":0,\"type\":\"USER_INPUT\",\"content\":\"<USER_REQUEST>Build Linux support</USER_REQUEST>\\nCommand Working Directory: /home/dev/repo\"}\n",
                "{\"step_index\":1,\"type\":\"PLANNER_RESPONSE\",\"content\":\"Full untruncated explanation with all details intact.\"}\n"
            ),
        )
        .unwrap();
        let lin_full_list = discover_local_sessions_in_home(
            &base,
            Some("/home/dev/repo"),
            AgentKind::Agy,
            None,
            &[],
        );
        assert_eq!(lin_full_list.len(), 1, "must not duplicate compact and full transcripts");
        assert!(
            lin_full_list[0].path.ends_with("transcript_full.jsonl"),
            "expected transcript_full.jsonl, got {}",
            lin_full_list[0].path
        );
        let full_raw = std::fs::read_to_string(&lin_full_list[0].path).unwrap();
        let parsed = parse_transcript(
            AgentKind::Agy,
            &lin_full_list[0].id,
            &lin_full_list[0].path,
            "Agy",
            &full_raw,
            full_raw.len() as u64,
            false,
        );
        assert_eq!(parsed.turns.len(), 1);
        assert!(parsed.turns[0]
            .final_response
            .as_deref()
            .unwrap_or("")
            .contains("Full untruncated explanation with all details intact."));

        // Incremental tail: initial + append + truncation reset
        let t1 = tail_local_file(claude_file.to_str().unwrap(), 0, 1024, 1024).unwrap();
        assert!(!t1.reset);
        assert_eq!(t1.start_offset, 0);
        assert!(t1.chunk.contains("Hello Windows"));
        assert!(t1.file_bytes > 0);

        use std::io::Write;
        let mut f = std::fs::OpenOptions::new().append(true).open(&claude_file).unwrap();
        writeln!(f, "{{\"type\":\"assistant\",\"message\":{{\"content\":[{{\"type\":\"text\",\"text\":\"Done\"}}]}}}}").unwrap();
        let t2 = tail_local_file(claude_file.to_str().unwrap(), t1.file_bytes, 1024, 1024).unwrap();
        assert!(!t2.reset);
        assert!(t2.chunk.contains("Done"));
        assert!(t2.file_bytes > t1.file_bytes);

        let _ = std::fs::remove_dir_all(&base);
    }

    #[cfg(unix)]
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
            &[],
        )
        .await
        .expect("discover_rex_ws_sessions")
        .candidates;
        eprintln!("rex ws discovered {} sessions", sessions.len());
        if let Some(first) = sessions.first() {
            eprintln!(
                "top session: {:?} {} ({} bytes) cwd={:?}",
                first.agent, first.title, first.file_bytes, first.cwd
            );
            let t1 = tail_rex_ws_file(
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
            assert!(t1.reset);
            assert!(t1.file_bytes > 0);
            assert!(!t1.chunk.is_empty());

            // Poll again at same offset -> zero-transfer skip when unchanged
            let t2 = tail_rex_ws_file(
                &pool,
                "local-rex-ws-test",
                &url,
                &sess.session_id,
                &block_id,
                &first.path,
                t1.file_bytes,
                64 * 1024,
            )
            .await
            .expect("tail_rex_ws_file unchanged");
            if t2.file_bytes == t1.file_bytes {
                assert!(!t2.reset);
                assert!(t2.chunk.is_empty());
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

        let base_norm = base.to_string_lossy().replace('\\', "/");
        let uri = if base_norm.starts_with('/') {
            format!("file://test-host{base_norm}")
        } else {
            format!("file://test-host/{base_norm}")
        };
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

    #[test]
    fn discovers_local_omp_and_pi_sessions_with_tty_boost_and_lock_skip() {
        let base = std::env::temp_dir().join(format!(
            "retty-omp-pi-disc-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&base);
        let omp_dir = base
            .join(".omp")
            .join("agent")
            .join("sessions")
            .join("-proj-app");
        let omp_tty = base.join(".omp").join("agent").join("terminal-sessions");
        let pi_dir = base
            .join(".pi")
            .join("agent")
            .join("sessions")
            .join("--Users-me-proj-app--");
        std::fs::create_dir_all(&omp_dir).unwrap();
        std::fs::create_dir_all(&omp_tty).unwrap();
        std::fs::create_dir_all(&pi_dir).unwrap();

        let ws = base.join("proj").join("app");
        let ws_str = ws.to_string_lossy().to_string();

        let omp_s1 = omp_dir.join("2026-12-08T07-04-41-100Z_omp-1.jsonl");
        let omp_s2 = omp_dir.join("2026-12-08T08-00-00-000Z_omp-2.jsonl");
        let omp_lock = omp_dir.join(".2026-12-08T07-04-41-100Z_omp-1.jsonl.lock.os");
        std::fs::write(
            &omp_s1,
            format!(
                "{{\"type\":\"title\",\"v\":1,\"title\":\"Active TTY session\"}}\n{{\"type\":\"session\",\"version\":3,\"id\":\"omp-1\",\"cwd\":{}}}\n",
                serde_json::to_string(&ws_str).unwrap()
            ),
        )
        .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(
            &omp_s2,
            format!(
                "{{\"type\":\"session\",\"version\":3,\"id\":\"omp-2\",\"cwd\":{}}}\n{{\"type\":\"message\",\"id\":\"m1\",\"parentId\":null,\"message\":{{\"role\":\"user\",\"content\":\"Newer non-tty\"}}}}\n",
                serde_json::to_string(&ws_str).unwrap()
            ),
        )
        .unwrap();
        std::fs::write(&omp_lock, "lock").unwrap();
        std::fs::write(
            omp_tty.join("ttys042"),
            format!("{}\n{}\n", ws_str, omp_s1.to_string_lossy()),
        )
        .unwrap();

        let pi_s1 = pi_dir.join("2026-12-08T09-00-00-000Z_pi-1.jsonl");
        std::fs::write(
            &pi_s1,
            format!(
                "{{\"type\":\"session\",\"version\":3,\"id\":\"pi-1\",\"cwd\":{}}}\n{{\"type\":\"session_info\",\"name\":\"Pi task\"}}\n",
                serde_json::to_string(&ws_str).unwrap()
            ),
        )
        .unwrap();

        let omp_cands = discover_local_sessions_in_home(
            &base,
            Some(&ws_str),
            AgentKind::Omp,
            None,
            &[],
        );
        assert_eq!(omp_cands[0].agent, AgentKind::Omp);
        assert_eq!(omp_cands[0].id, "omp-1", "TTY-pinned session should rank first: {omp_cands:?}");
        assert_eq!(omp_cands[0].title, "Active TTY session");
        assert!(omp_cands.iter().all(|c| !c.path.contains(".lock")));

        let pi_cands = discover_local_sessions_in_home(
            &base,
            Some(&ws_str),
            AgentKind::Pi,
            None,
            &[],
        );
        assert_eq!(pi_cands.len(), 1);
        assert_eq!(pi_cands[0].agent, AgentKind::Pi);
        assert_eq!(pi_cands[0].id, "pi-1");
        assert_eq!(pi_cands[0].title, "Pi task");

        // Brand-new Claude pane in the same directory MUST NOT receive OMP/Pi transcripts
        let claude_cands = discover_local_sessions_in_home(
            &base,
            Some(&ws_str),
            AgentKind::Claude,
            None,
            &[],
        );
        assert!(claude_cands.is_empty(), "expected no cross-agent candidates, got: {claude_cands:?}");

        let _ = std::fs::remove_dir_all(&base);
    }

    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    #[test]
    fn discovers_and_reads_local_opencode_v2_sqlite_sessions() {
        let base = std::env::temp_dir().join(format!(
            "retty-opencode-sqlite-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&base);
        let oc_dir = base.join(".local").join("share").join("opencode");
        std::fs::create_dir_all(&oc_dir).unwrap();
        let db_path = oc_dir.join("opencode.db");
        let ws = base.join("proj").join("demo");
        let ws_str = ws.to_string_lossy().to_string();

        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE session_v2 (
                id TEXT PRIMARY KEY, parent_id TEXT, directory TEXT NOT NULL,
                title TEXT, agent TEXT, model TEXT, cost REAL DEFAULT 0,
                tokens_input INTEGER DEFAULT 0, tokens_output INTEGER DEFAULT 0,
                time_updated INTEGER NOT NULL, time_archived INTEGER
             );
             CREATE TABLE session_message (
                id TEXT PRIMARY KEY, session_id TEXT NOT NULL, type TEXT NOT NULL,
                seq INTEGER NOT NULL, time_created INTEGER NOT NULL, data TEXT NOT NULL
             );
             CREATE TABLE session_part (
                message_id TEXT NOT NULL, session_id TEXT NOT NULL, ordinal INTEGER NOT NULL,
                type TEXT NOT NULL, time_created INTEGER NOT NULL, data TEXT NOT NULL
             );
             CREATE TABLE todo (
                session_id TEXT NOT NULL, content TEXT NOT NULL, status TEXT NOT NULL,
                priority TEXT NOT NULL, position INTEGER NOT NULL
             );",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO session_v2 (id, parent_id, directory, title, agent, model, cost, tokens_input, tokens_output, time_updated, time_archived)
             VALUES ('ses_1', NULL, ?1, 'OpenCode SQLite test', 'build', '{\"id\":\"claude-sonnet-4-6\",\"variant\":\"high\"}', 0.15, 5000, 400, 1797259446793, NULL)",
            [&ws_str],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO session_message (id, session_id, type, seq, time_created, data)
             VALUES ('m1', 'ses_1', 'user', 1, 1797259400000, '{\"text\":\"Check main.rs\",\"files\":[]}')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO session_message (id, session_id, type, seq, time_created, data)
             VALUES ('m2', 'ses_1', 'assistant', 2, 1797259410000, '{\"agent\":\"build\",\"model\":{\"id\":\"claude-sonnet-4-6\",\"variant\":\"high\"},\"tokens\":{\"input\":5000,\"output\":400,\"cache\":{\"read\":10000,\"write\":0}}}')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO session_part (message_id, session_id, ordinal, type, time_created, data)
             VALUES ('m2', 'ses_1', 0, 'text', 1797259410100, '{\"type\":\"text\",\"text\":\"Everything in main.rs looks clean.\"}')",
            [],
        )
        .unwrap();
        drop(conn);

        let cands = discover_local_sessions_in_home(
            &base,
            Some(&ws_str),
            AgentKind::OpenCode,
            None,
            &[],
        );
        assert_eq!(cands.len(), 1);
        assert_eq!(cands[0].agent, AgentKind::OpenCode);
        assert_eq!(cands[0].id, "ses_1");
        assert!(cands[0].cwd_match);

        let (parsed_db, parsed_sid) = parse_opencode_virtual_path(&cands[0].path).unwrap();
        let jsonl = read_local_opencode_session_jsonl(parsed_db, parsed_sid).unwrap();
        let snap = parse_transcript(
            AgentKind::OpenCode,
            parsed_sid,
            &cands[0].path,
            "OpenCode",
            &jsonl,
            jsonl.len() as u64,
            false,
        );
        assert_eq!(snap.title, "OpenCode SQLite test");
        assert_eq!(snap.turns.len(), 1);
        assert_eq!(snap.turns[0].user_text, "Check main.rs");
        assert_eq!(
            snap.turns[0].final_response.as_deref(),
            Some("Everything in main.rs looks clean.")
        );
        let usage = snap.usage.as_ref().unwrap();
        assert_eq!(usage.thinking_level.as_deref(), Some("High"));
        assert_eq!(usage.mode_label.as_deref(), Some("Build"));
        assert_eq!(usage.cost_label.as_deref(), Some("$0.15"));

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn persistent_quota_cache_round_trips_across_restarts_and_dedupes_auto_probe() {
        let base = std::env::temp_dir().join(format!("retty-quota-cache-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let cache_file = base.join("quota_cache.json");

        {
            let c1 = TranscriptTailCache::with_storage_path(Some(cache_file.clone()));
            c1.store_quota(
                "local",
                AgentKind::Agy,
                Some("Gemini Neon (High)"),
                Some("Ultra".into()),
                vec![
                    QuotaWindow {
                        label: "5h".into(),
                        used_percent: 12,
                        reset_hint: Some("3h 10m".into()),
                    },
                    QuotaWindow {
                        label: "7d".into(),
                        used_percent: 45,
                        reset_hint: None,
                    },
                ],
                None,
            );
            c1.store_quota(
                "local",
                AgentKind::Agy,
                Some("Claude Opus 5.5"),
                Some("Ultra".into()),
                vec![
                    QuotaWindow {
                        label: "5h".into(),
                        used_percent: 0,
                        reset_hint: None,
                    },
                    QuotaWindow {
                        label: "7d".into(),
                        used_percent: 3,
                        reset_hint: None,
                    },
                ],
                None,
            );
        }

        // Simulate app restart with a brand-new cache reading the same file
        let c2 = TranscriptTailCache::with_storage_path(Some(cache_file.clone()));
        let mut usage: Option<AgentUsageSummary> = None;
        c2.merge_and_cache_quota("local", AgentKind::Agy, Some("Gemini Neon (High)"), &mut usage);
        let u = usage.expect("restored Gemini quota from disk");
        assert_eq!(u.plan_label.as_deref(), Some("Ultra"));
        assert_eq!(u.quota_windows.len(), 2);
        assert_eq!(u.quota_windows[0].used_percent, 12);
        assert_eq!(u.quota_windows[1].used_percent, 45);

        let mut claude_usage: Option<AgentUsageSummary> = None;
        c2.merge_and_cache_quota("local", AgentKind::Agy, Some("Claude Opus 5.5"), &mut claude_usage);
        let cu = claude_usage.expect("restored Claude 3P quota from disk");
        assert_eq!(cu.quota_windows[0].used_percent, 0);
        assert_eq!(cu.quota_windows[1].used_percent, 3);

        // Freshly cached quota blocks redundant automatic probe, while manual click still runs
        assert!(!c2.try_begin_slash_usage_probe("local", "blk-1", AgentKind::Agy, Some("Gemini Neon"), false));
        assert!(c2.try_begin_slash_usage_probe("local", "blk-1", AgentKind::Agy, Some("Gemini Neon"), true));
        c2.finish_slash_usage_probe("local", "blk-1");

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn opencode_wal_mirror_reads_live_wal_without_mutating_base_db() {
        let base = std::env::temp_dir().join(format!(
            "retty-opencode-wal-mirror-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&base);
        let src_dir = base.join("src");
        let mirror_dir = base.join("mirror");
        std::fs::create_dir_all(&src_dir).unwrap();
        std::fs::create_dir_all(&mirror_dir).unwrap();

        let src_db = src_dir.join("opencode.db");
        let conn = rusqlite::Connection::open(&src_db).unwrap();
        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA wal_autocheckpoint=0;
             CREATE TABLE session_v2 (
                 id TEXT PRIMARY KEY, parent_id TEXT, directory TEXT, title TEXT,
                 agent TEXT, model TEXT, cost REAL, tokens_input INTEGER,
                 tokens_output INTEGER, time_updated INTEGER, time_archived INTEGER
             );
             CREATE TABLE session_message (
                 id TEXT PRIMARY KEY, session_id TEXT, type TEXT, seq INTEGER,
                 time_created INTEGER, data TEXT
             );
             CREATE TABLE session_part (
                 message_id TEXT, session_id TEXT, ordinal INTEGER, type TEXT,
                 time_created INTEGER, data TEXT
             );
             INSERT INTO session_v2 VALUES ('ses_old', NULL, '/repo', 'Old', 'build', '{}', 0.0, 10, 10, 1000, NULL);",
        )
        .unwrap();
        // Checkpoint schema + old row into base DB, then insert live row ONLY in WAL.
        let _: (i64, i64, i64) = conn
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })
            .unwrap();
        conn.execute(
            "INSERT INTO session_v2 VALUES ('ses_wal', NULL, '/repo/live', 'Live WAL Session', 'build', '{\"id\":\"gpt-5\"}', 0.05, 100, 50, 2000, NULL)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO session_message VALUES ('m1', 'ses_wal', 'user', 1, 2000, '{\"text\":\"hello wal\"}')",
            [],
        )
        .unwrap();

        // Copy ONLY opencode.db + opencode.db-wal (no -shm), simulating Rex WS download
        let m_db = mirror_dir.join("opencode.db");
        let m_wal = mirror_dir.join("opencode.db-wal");
        std::fs::copy(&src_db, &m_db).unwrap();
        std::fs::copy(src_dir.join("opencode.db-wal"), &m_wal).unwrap();
        let before_bytes = std::fs::read(&m_db).unwrap();

        let rows = discover_opencode_sessions_in_db(
            &m_db,
            "/remote/.local/share/opencode/opencode.db",
            "/repo/live",
            true,
            false,
        );
        assert!(
            rows.iter().any(|(c, _, _)| c.id == "ses_wal" && c.title == "Live WAL Session"),
            "expected live WAL session to be visible in mirror: {rows:?}"
        );

        let jsonl =
            read_opencode_session_jsonl_in_db(m_db.to_str().unwrap(), "ses_wal", true).unwrap();
        assert!(jsonl.contains("hello wal"), "expected WAL message in jsonl: {jsonl}");

        let after_bytes = std::fs::read(&m_db).unwrap();
        assert_eq!(
            before_bytes, after_bytes,
            "mirror read must NOT checkpoint or mutate cached base opencode.db"
        );

        drop(conn);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn discovers_and_reads_local_and_wal_mirror_hermes_sqlite_sessions() {
        let base = std::env::temp_dir().join(format!(
            "retty-hermes-wal-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&base);
        let src_dir = base.join(".hermes");
        let mirror_dir = base.join("mirror");
        std::fs::create_dir_all(&src_dir).unwrap();
        std::fs::create_dir_all(&mirror_dir).unwrap();

        let src_db = src_dir.join("state.db");
        let conn = rusqlite::Connection::open(&src_db).unwrap();
        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             CREATE TABLE sessions (
               id TEXT PRIMARY KEY,
               source TEXT NOT NULL,
               model TEXT,
               model_config TEXT,
               started_at REAL NOT NULL,
               ended_at REAL,
               cwd TEXT,
               title TEXT,
               display_name TEXT,
               input_tokens INTEGER DEFAULT 0,
               output_tokens INTEGER DEFAULT 0,
               cache_read_tokens INTEGER DEFAULT 0,
               cache_write_tokens INTEGER DEFAULT 0,
               reasoning_tokens INTEGER DEFAULT 0,
               estimated_cost_usd REAL,
               actual_cost_usd REAL,
               archived INTEGER NOT NULL DEFAULT 0,
               last_activity_at REAL
             );
             CREATE TABLE messages (
               id INTEGER PRIMARY KEY AUTOINCREMENT,
               session_id TEXT NOT NULL,
               role TEXT NOT NULL,
               content TEXT,
               tool_call_id TEXT,
               tool_calls TEXT,
               tool_name TEXT,
               timestamp REAL NOT NULL,
               reasoning TEXT,
               reasoning_content TEXT,
               active INTEGER NOT NULL DEFAULT 1
             );
             INSERT INTO sessions (id, source, model, model_config, started_at, ended_at, cwd, title, input_tokens, output_tokens, actual_cost_usd)
             VALUES ('20261220_100000_aaa111', 'cli', 'gpt-5.6-sol', '{\"reasoning_config\":{\"effort\":\"high\"}}', 1797750000.0, 1797750100.0, '/repo/retty', 'Old Hermes Session', 1000, 200, 0.05);
             INSERT INTO messages (session_id, role, content, timestamp)
             VALUES ('20261220_100000_aaa111', 'user', 'Hello Hermes', 1797750001.0),
                    ('20261220_100000_aaa111', 'assistant', 'Hi from Hermes!', 1797750005.0);",
        )
        .unwrap();
        let _: (i64, i64, i64) = conn
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })
            .unwrap();

        // Write a brand-new active CLI session purely into WAL (uncheckpointed)
        conn.execute(
            "INSERT INTO sessions (id, source, model, model_config, started_at, ended_at, cwd, title, input_tokens, output_tokens, actual_cost_usd)
             VALUES ('20261220_175000_bbb222', 'cli', 'gpt-6.2-sol', '{\"reasoning_config\":{\"effort\":\"medium\"}}', 1797760000.0, NULL, '/repo/retty', 'Live WAL Hermes', 5000, 800, 0.12)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO messages (session_id, role, content, timestamp)
             VALUES ('20261220_175000_bbb222', 'user', 'Inspect WAL live', 1797760001.0)",
            [],
        )
        .unwrap();

        // 1. Local discovery sees both sessions, ranking active CLI session first
        let local_cands = discover_local_sessions_in_home(
            &base,
            Some("/repo/retty"),
            AgentKind::Hermes,
            None,
            &[],
        );
        assert!(
            local_cands.iter().any(|c| c.id == "20261220_175000_bbb222" && c.agent == AgentKind::Hermes),
            "expected Hermes local session: {local_cands:?}"
        );
        assert_eq!(local_cands[0].id, "20261220_175000_bbb222");

        // 2. Copy ONLY state.db + state.db-wal (no -shm), simulating Rex WS mirror
        let m_db = mirror_dir.join("state.db");
        let m_wal = mirror_dir.join("state.db-wal");
        std::fs::copy(&src_db, &m_db).unwrap();
        std::fs::copy(src_dir.join("state.db-wal"), &m_wal).unwrap();
        let before_bytes = std::fs::read(&m_db).unwrap();

        let rows = discover_hermes_sessions_in_db(
            &m_db,
            "/remote/.hermes/state.db",
            "/repo/retty",
            true,
            false,
        );
        assert!(
            rows.iter().any(|(c, _, _, _)| c.id == "20261220_175000_bbb222" && c.title == "Live WAL Hermes"),
            "expected live WAL Hermes session in mirror: {rows:?}"
        );

        let jsonl = read_hermes_session_jsonl_in_db(
            m_db.to_str().unwrap(),
            "20261220_175000_bbb222",
            true,
        )
        .unwrap();
        let snap = crate::agent_chat::parse_transcript(
            AgentKind::Hermes,
            "20261220_175000_bbb222",
            "hermes:///remote/.hermes/state.db#20261220_175000_bbb222",
            "Hermes",
            &jsonl,
            jsonl.len() as u64,
            false,
        );
        assert_eq!(snap.title, "Live WAL Hermes");
        assert_eq!(snap.turns.len(), 1);
        assert_eq!(snap.turns[0].user_text, "Inspect WAL live");
        assert_eq!(
            snap.usage.as_ref().and_then(|u| u.thinking_level.as_deref()),
            Some("Medium")
        );

        let after_bytes = std::fs::read(&m_db).unwrap();
        assert_eq!(
            before_bytes, after_bytes,
            "mirror read must NOT checkpoint or mutate cached base state.db"
        );

        drop(conn);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[tokio::test]
    #[ignore]
    async fn live_https_rex_ws_opencode_smoke() {
        let url = std::env::var("RETTY_TEST_HTTPS_URL")
            .expect("set RETTY_TEST_HTTPS_URL=https://host.tailnet.ts.net");
        let (ctrl, _ev, _cl) = crate::rex::control::ControlClient::connect(&url, None)
            .await
            .expect("connect https rex control");
        let list: crate::rex::protocol::SessionList = ctrl
            .call_as("session.list", None)
            .await
            .expect("session.list");
        let sess = list.sessions.first().expect("at least one rex session");
        let attach: crate::rex::protocol::AttachResult = ctrl
            .call_as(
                "session.attach",
                Some(serde_json::json!({ "session_id": sess.session_id })),
            )
            .await
            .expect("session.attach");
        let block_id = attach
            .view
            .windows
            .iter()
            .flat_map(|w| w.terminal_blocks())
            .next()
            .map(|b| b.block_id.clone())
            .expect("at least one terminal block");

        let pool = crate::rex::fs::RexFsPool::new();
        let cands = discover_rex_ws_sessions(
            &pool,
            "tailscale-test",
            &url,
            &sess.session_id,
            &block_id,
            Some("/Users/zfu/proj/android_proj/retty"),
            AgentKind::OpenCode,
            None,
            &[],
            &[],
        )
        .await
        .expect("discover_rex_ws_sessions for OpenCode")
        .candidates;
        assert!(!cands.is_empty(), "expected at least one OpenCode candidate");
        let first = &cands[0];
        println!(
            "Discovered OpenCode over HTTPS Rex WS: id={} title={:?} path={} cwd={:?}",
            first.id, first.title, first.path, first.cwd
        );
        let (db_path, oc_sid) = parse_opencode_virtual_path(&first.path).unwrap();
        let jsonl = fetch_rex_ws_opencode_session(
            &pool,
            "tailscale-test",
            &url,
            &sess.session_id,
            &block_id,
            db_path,
            oc_sid,
        )
        .await
        .expect("fetch_rex_ws_opencode_session");
        let snap = parse_transcript(
            AgentKind::OpenCode,
            oc_sid,
            &first.path,
            &first.title,
            &jsonl,
            jsonl.len() as u64,
            false,
        );
        println!(
            "Loaded OpenCode snapshot over HTTPS Rex WS: title={:?} turns={} model={:?}",
            snap.title,
            snap.turns.len(),
            snap.usage.as_ref().and_then(|u| u.model.as_deref())
        );
        assert!(!snap.turns.is_empty(), "expected parsed OpenCode turns");
    }

    #[tokio::test]
    async fn tail_cache_reuses_snapshot_on_no_change_and_parses_appends_incrementally() {
        let dir = std::env::temp_dir().join(format!(
            "retty-tail-cache-test-{}",
            std::process::id()
        ));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("transcript.jsonl");
        let path_str = path.to_string_lossy().into_owned();

        let line1 = "{\"type\":\"USER_INPUT\",\"content\":\"First question\",\"created_at\":\"2026-12-20T10:00:00Z\"}\n";
        let line2 = "{\"type\":\"PLANNER_RESPONSE\",\"model\":\"gemini-3-pro\",\"content\":\"First answer\",\"created_at\":\"2026-12-20T10:00:02Z\"}\n";
        std::fs::write(&path, format!("{line1}{line2}")).unwrap();

        let cache = TranscriptTailCache::with_storage_path(None);

        // Initial read
        let t1 = tail_local_file(&path_str, 0, 1024 * 1024, 1024 * 1024).unwrap();
        let off1 = t1.file_bytes;
        let snap1 = cache
            .apply_tail_and_parse(
                "local",
                "s1",
                &path_str,
                AgentKind::Agy,
                "Agy",
                false,
                0,
                t1,
                1024 * 1024,
                MAX_CACHED_BUFFER_BYTES_LOCAL,
            )
            .await
            .unwrap();
        assert_eq!(snap1.turns.len(), 1);
        assert_eq!(snap1.turns[0].final_response.as_deref(), Some("First answer"));

        // Unchanged second poll -> hits CachedParsedSnapshot
        let t2 = tail_local_file(&path_str, off1, 1024 * 1024, 1024 * 1024).unwrap();
        let off2 = t2.file_bytes;
        assert_eq!(off2, off1);
        assert!(t2.chunk.is_empty());
        let snap2 = cache
            .apply_tail_and_parse(
                "local",
                "s1",
                &path_str,
                AgentKind::Agy,
                "Agy",
                false,
                off1,
                t2,
                1024 * 1024,
                MAX_CACHED_BUFFER_BYTES_LOCAL,
            )
            .await
            .unwrap();
        assert_eq!(snap2, snap1);

        // Append a second turn -> parsed incrementally
        let line3 = "{\"type\":\"USER_INPUT\",\"content\":\"Second question\",\"created_at\":\"2026-12-20T10:01:00Z\"}\n";
        let line4 = "{\"type\":\"PLANNER_RESPONSE\",\"model\":\"gemini-3-pro\",\"content\":\"Second answer\",\"created_at\":\"2026-12-20T10:01:02Z\"}\n";
        let full = format!("{line1}{line2}{line3}{line4}");
        std::fs::write(&path, &full).unwrap();

        let t3 = tail_local_file(&path_str, off2, 1024 * 1024, 1024 * 1024).unwrap();
        let off3 = t3.file_bytes;
        assert!(!t3.reset);
        assert!(!t3.chunk.is_empty());
        let snap3 = cache
            .apply_tail_and_parse(
                "local",
                "s1",
                &path_str,
                AgentKind::Agy,
                "Agy",
                false,
                off2,
                t3,
                1024 * 1024,
                MAX_CACHED_BUFFER_BYTES_LOCAL,
            )
            .await
            .unwrap();
        let expected_full = parse_transcript(
            AgentKind::Agy,
            "s1",
            &path_str,
            "Agy",
            &full,
            off3,
            false,
        );
        assert_eq!(snap3, expected_full);
        assert_eq!(snap3.turns.len(), 2);

        // Reset (force_reload equivalent) cleanly rebuilds from offset 0
        cache.reset_path("local", &path_str);
        let t4 = tail_local_file(&path_str, 0, 1024 * 1024, 1024 * 1024).unwrap();
        let snap4 = cache
            .apply_tail_and_parse(
                "local",
                "s1",
                &path_str,
                AgentKind::Agy,
                "Agy",
                false,
                0,
                t4,
                1024 * 1024,
                MAX_CACHED_BUFFER_BYTES_LOCAL,
            )
            .await
            .unwrap();
        assert_eq!(snap4, expected_full);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn fast_initial_tail_flags_earlier_history_and_expands_cleanly() {
        let dir = std::env::temp_dir().join(format!(
            "retty-fast-tail-test-{}",
            std::process::id()
        ));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("large_transcript.jsonl");
        let path_str = path.to_string_lossy().into_owned();

        // Generate 80 turns totaling ~700 KB (> FAST_INITIAL_BYTES = 512 KB)
        let pad = "x".repeat(8000);
        let mut raw = String::with_capacity(750_000);
        for i in 0..80 {
            raw.push_str(&format!(
                "{{\"type\":\"USER_INPUT\",\"content\":\"Turn {i} prompt\",\"created_at\":\"2026-12-20T10:{:02}:{:02}Z\"}}\n",
                i / 60,
                i % 60
            ));
            raw.push_str(&format!(
                "{{\"type\":\"PLANNER_RESPONSE\",\"model\":\"gemini-3-pro\",\"content\":\"Turn {i} reply {pad}\",\"created_at\":\"2026-12-20T10:{:02}:{:02}Z\"}}\n",
                i / 60,
                i % 60
            ));
        }
        std::fs::write(&path, &raw).unwrap();
        assert!(raw.len() > FAST_INITIAL_BYTES);

        let cache = TranscriptTailCache::with_storage_path(None);

        // 1. Fast initial tail (512 KB) loads latest turns and flags has_earlier_history
        let t1 =
            tail_local_file(&path_str, 0, FAST_INITIAL_BYTES, MAX_LOCAL_INITIAL_BYTES).unwrap();
        let snap_fast = cache
            .apply_tail_and_parse(
                "local",
                "large",
                &path_str,
                AgentKind::Agy,
                "Agy",
                false,
                0,
                t1,
                FAST_INITIAL_BYTES,
                MAX_CACHED_BUFFER_BYTES_LOCAL,
            )
            .await
            .unwrap();
        assert!(snap_fast.has_earlier_history, "expected has_earlier_history=true");
        assert!(snap_fast.earlier_bytes > 100_000);
        assert!(snap_fast.turns.len() < 80 && snap_fast.turns.len() >= 40);
        assert_eq!(snap_fast.turns.last().unwrap().user_text, "Turn 79 prompt");

        // 2. True incremental backward byte-range read recovers remaining earlier bytes
        let range = read_local_byte_range(&path_str, snap_fast.earlier_bytes, BACKWARD_CHUNK_BYTES_LOCAL).unwrap();
        assert!(!range.reset);
        assert_eq!(range.start_offset, 0);
        let snap_full = cache
            .apply_prepend_and_parse(
                "local",
                "large",
                &path_str,
                AgentKind::Agy,
                "Agy",
                false,
                range,
                MAX_CACHED_BUFFER_BYTES_LOCAL,
            )
            .await
            .unwrap();
        assert!(!snap_full.has_earlier_history, "expected has_earlier_history=false");
        assert_eq!(snap_full.earlier_bytes, 0);
        assert_eq!(snap_full.turns.len(), 80);
        assert_eq!(snap_full.turns.first().unwrap().user_text, "Turn 0 prompt");
        assert_eq!(snap_full.turns.last().unwrap().user_text, "Turn 79 prompt");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn incremental_backward_range_paging_preserves_turn_ids_and_order() {
        let dir = std::env::temp_dir().join(format!(
            "retty-backward-paging-test-{}",
            std::process::id()
        ));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("multi_chunk.jsonl");
        let path_str = path.to_string_lossy().into_owned();

        // Build ~2.2 MB JSONL (260 turns) including two duplicate timestamp-less turns ("ok")
        let pad = "a".repeat(8000);
        let mut raw = String::with_capacity(2_300_000);
        for i in 0..260 {
            if i == 10 || i == 250 {
                raw.push_str("{\"type\":\"USER_INPUT\",\"content\":\"ok\"}\n");
                raw.push_str(&format!(
                    "{{\"type\":\"PLANNER_RESPONSE\",\"model\":\"gemini-3-pro\",\"content\":\"Duplicate ok {i} {pad}\"}}\n"
                ));
            } else {
                let min = i / 60;
                let sec = i % 60;
                raw.push_str(&format!(
                    "{{\"type\":\"USER_INPUT\",\"content\":\"Turn {i} prompt\",\"created_at\":\"2026-12-20T11:{min:02}:{sec:02}Z\"}}\n"
                ));
                raw.push_str(&format!(
                    "{{\"type\":\"PLANNER_RESPONSE\",\"model\":\"gemini-3-pro\",\"content\":\"Turn {i} reply {pad}\",\"created_at\":\"2026-12-20T11:{min:02}:{sec:02}Z\"}}\n"
                ));
            }
        }
        std::fs::write(&path, &raw).unwrap();
        assert!(raw.len() > 2_000_000);

        let cache = TranscriptTailCache::with_storage_path(None);
        let t_init =
            tail_local_file(&path_str, 0, FAST_INITIAL_BYTES, MAX_LOCAL_INITIAL_BYTES).unwrap();
        let initial_end = t_init.file_bytes;
        let mut snap = cache
            .apply_tail_and_parse(
                "local",
                "paged",
                &path_str,
                AgentKind::Agy,
                "Agy",
                false,
                0,
                t_init,
                FAST_INITIAL_BYTES,
                MAX_CACHED_BUFFER_BYTES_LOCAL,
            )
            .await
            .unwrap();
        assert!(snap.has_earlier_history);
        assert!(snap.turns.len() < 100);

        // Record stable IDs for an interior anchor turn, the bottom duplicate "ok" turn, and the last turn
        let anchor_turn = snap.turns[snap.turns.len() / 2].clone();
        let dup_ok_turn = snap
            .turns
            .iter()
            .find(|t| t.user_text == "ok")
            .expect("expected bottom ok turn")
            .clone();
        let last_turn = snap.turns.last().unwrap().clone();

        let mut steps = 0usize;
        while snap.has_earlier_history {
            let prev_earlier = snap.earlier_bytes;
            let prev_turns = snap.turns.len();
            let range = read_local_byte_range(&path_str, prev_earlier, 600_000).unwrap();
            assert!(!range.reset);
            assert!(range.start_offset < prev_earlier);
            snap = cache
                .apply_prepend_and_parse(
                    "local",
                    "paged",
                    &path_str,
                    AgentKind::Agy,
                    "Agy",
                    false,
                    range,
                    MAX_CACHED_BUFFER_BYTES_LOCAL,
                )
                .await
                .unwrap();
            assert!(snap.earlier_bytes < prev_earlier);
            assert!(snap.turns.len() >= prev_turns);
            // Existing turn IDs must stay invariant across every backward prepend step
            assert!(
                snap.turns.iter().any(|t| t.id == anchor_turn.id && t.user_text == anchor_turn.user_text),
                "anchor turn ID drifted at step {steps}"
            );
            assert!(
                snap.turns.iter().any(|t| t.id == dup_ok_turn.id && t.user_text == "ok"),
                "duplicate ok turn ID drifted at step {steps}"
            );
            assert_eq!(snap.turns.last().unwrap().id, last_turn.id);
            steps += 1;
            assert!(steps < 12, "too many backward paging steps");
        }
        assert!(steps >= 3, "expected multiple backward range chunks, got {steps}");
        assert_eq!(snap.earlier_bytes, 0);
        assert_eq!(snap.turns.len(), 260);
        let expected_full = parse_transcript(
            AgentKind::Agy,
            "paged",
            &path_str,
            "Agy",
            &raw,
            raw.len() as u64,
            false,
        );
        assert_eq!(snap.turns, expected_full.turns);

        // Live append after backward paging still works incrementally
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
        writeln!(
            f,
            "{{\"type\":\"USER_INPUT\",\"content\":\"Turn 260 live\",\"created_at\":\"2026-12-20T12:00:00Z\"}}"
        )
        .unwrap();
        writeln!(
            f,
            "{{\"type\":\"PLANNER_RESPONSE\",\"model\":\"gemini-3-pro\",\"content\":\"Turn 260 reply\",\"created_at\":\"2026-12-20T12:00:01Z\"}}"
        )
        .unwrap();
        let t_live =
            tail_local_file(&path_str, initial_end, FAST_INITIAL_BYTES, MAX_LOCAL_INITIAL_BYTES)
                .unwrap();
        let snap_live = cache
            .apply_tail_and_parse(
                "local",
                "paged",
                &path_str,
                AgentKind::Agy,
                "Agy",
                false,
                initial_end,
                t_live,
                FAST_INITIAL_BYTES,
                MAX_CACHED_BUFFER_BYTES_LOCAL,
            )
            .await
            .unwrap();
        assert_eq!(snap_live.turns.len(), 261);
        assert_eq!(snap_live.turns.first().unwrap().user_text, "Turn 0 prompt");
        assert_eq!(snap_live.turns.last().unwrap().user_text, "Turn 260 live");
        assert!(!snap_live.has_earlier_history);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn read_local_byte_range_handles_giant_single_line() {
        let dir = std::env::temp_dir().join(format!(
            "retty-giant-line-test-{}",
            std::process::id()
        ));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("giant.jsonl");
        let path_str = path.to_string_lossy().into_owned();

        let line0 = "{\"type\":\"USER_INPUT\",\"content\":\"Early prompt\"}\n";
        let giant_payload = "z".repeat(1_200_000);
        let line1 = format!("{{\"type\":\"PLANNER_RESPONSE\",\"content\":\"{giant_payload}\"}}\n");
        let line2 = "{\"type\":\"USER_INPUT\",\"content\":\"Tail prompt\"}\n";
        std::fs::write(&path, format!("{line0}{line1}{line2}")).unwrap();

        let end_offset = (line0.len() + line1.len()) as u64;
        // Requesting 500 KB falls strictly inside line1 (1.2 MB), triggering the 4 MB giant-line retry.
        let res = read_local_byte_range(&path_str, end_offset, 500_000).unwrap();
        assert!(!res.reset);
        assert_eq!(res.start_offset, 0);
        assert!(res.chunk.contains("Early prompt"));
        assert!(res.chunk.contains(&giant_payload[..64]));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn claude_pid_session_file_gives_exact_match_and_prevents_fresh_cross_binding() {
        let dir = std::env::temp_dir().join(format!("retty_claude_pid_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let cwd = "/Users/zfu/proj/demo";
        let proj_dir = dir
            .join(".claude")
            .join("projects")
            .join("-Users-zfu-proj-demo");
        let sess_dir = dir.join(".claude").join("sessions");
        std::fs::create_dir_all(&proj_dir).unwrap();
        std::fs::create_dir_all(&sess_dir).unwrap();

        let older_id = "11111111-1111-1111-1111-111111111111";
        let newer_id = "22222222-2222-2222-2222-222222222222";
        let fresh_id = "33333333-3333-3333-3333-333333333333";

        std::fs::write(
            proj_dir.join(format!("{older_id}.jsonl")),
            format!("{{\"type\":\"user\",\"cwd\":\"{cwd}\",\"message\":{{\"content\":\"Older pinned chat\"}}}}\n"),
        )
        .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(
            proj_dir.join(format!("{newer_id}.jsonl")),
            format!("{{\"type\":\"user\",\"cwd\":\"{cwd}\",\"message\":{{\"content\":\"Newer unrelated chat\"}}}}\n"),
        )
        .unwrap();

        // PID 42001 belongs to `older_id`, even though `newer_id` has a fresher mtime in the same CWD!
        std::fs::write(
            sess_dir.join("42001.json"),
            format!("{{\"pid\":42001,\"sessionId\":\"{older_id}\",\"cwd\":\"{cwd}\"}}"),
        )
        .unwrap();
        let disc_existing = discover_local_sessions_in_home_with_pids(
            &dir,
            Some(cwd),
            AgentKind::Claude,
            None,
            &[],
            &[42001],
        );
        assert_eq!(disc_existing.exact_session_id.as_deref(), Some(older_id));
        assert_eq!(disc_existing.candidates.first().map(|c| c.id.as_str()), Some(older_id));
        assert!(disc_existing.candidates[0].exact_match);
        let picked_existing = crate::agent_chat::select_best_session_candidate(
            &disc_existing.candidates,
            AgentKind::Claude,
            Some(cwd),
            None,
            disc_existing.exact_session_id.as_deref(),
            crate::agent_chat::LiveScreenSessionState::Ongoing,
        )
        .expect("should bind to exact PID session");
        assert_eq!(picked_existing.id, older_id);

        // PID 42002 is a brand-new `claude` whose `fresh_id.jsonl` has not been created yet -> MUST NOT cross-bind!
        std::fs::write(
            sess_dir.join("42002.json"),
            format!("{{\"pid\":42002,\"sessionId\":\"{fresh_id}\",\"cwd\":\"{cwd}\"}}"),
        )
        .unwrap();
        let disc_fresh = discover_local_sessions_in_home_with_pids(
            &dir,
            Some(cwd),
            AgentKind::Claude,
            None,
            &[],
            &[42002],
        );
        assert_eq!(disc_fresh.exact_session_id.as_deref(), Some(fresh_id));
        assert!(crate::agent_chat::select_best_session_candidate(
            &disc_fresh.candidates,
            AgentKind::Claude,
            Some(cwd),
            None,
            disc_fresh.exact_session_id.as_deref(),
            crate::agent_chat::LiveScreenSessionState::Ongoing,
        )
        .is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn omp_tty_session_file_gives_exact_match_and_prevents_fresh_cross_binding() {
        let dir = std::env::temp_dir().join(format!(
            "retty-omp-exact-tty-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let sess_dir = dir
            .join(".omp")
            .join("agent")
            .join("sessions")
            .join("-proj-retty");
        let tty_dir = dir.join(".omp").join("agent").join("terminal-sessions");
        std::fs::create_dir_all(&sess_dir).unwrap();
        std::fs::create_dir_all(&tty_dir).unwrap();

        let cwd = "/Users/zfu/proj/retty";
        let older_id = "01a25478-038c-7764-9123-6ef8f33c6858";
        let newer_id = "01a29388-4398-7579-8983-d516dda366c5";
        let fresh_id = "01a2ffff-1111-2222-3333-444455556666";
        let older_path = sess_dir.join(format!("2026-12-08T07-04-41-100Z_{older_id}.jsonl"));
        let newer_path = sess_dir.join(format!("2026-12-20T12-58-30-680Z_{newer_id}.jsonl"));
        let fresh_path = sess_dir.join(format!("2026-12-21T05-00-00-000Z_{fresh_id}.jsonl"));

        std::fs::write(
            &older_path,
            format!(
                "{{\"type\":\"session\",\"version\":3,\"id\":\"{older_id}\",\"cwd\":\"{cwd}\"}}\n\
                 {{\"type\":\"message\",\"message\":{{\"role\":\"user\",\"content\":\"Older pinned omp chat\"}}}}\n"
            ),
        )
        .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(
            &newer_path,
            format!(
                "{{\"type\":\"session\",\"version\":3,\"id\":\"{newer_id}\",\"cwd\":\"{cwd}\"}}\n\
                 {{\"type\":\"message\",\"message\":{{\"role\":\"user\",\"content\":\"Newer unrelated omp chat\"}}}}\n"
            ),
        )
        .unwrap();

        // TTY ttys042 points to `older_path` even though `newer_path` is fresher in the same CWD
        std::fs::write(
            tty_dir.join("ttys042"),
            format!("{cwd}\n{}\ncwdstat 1 2\n", older_path.display()),
        )
        .unwrap();
        let exact_existing = resolve_omp_session_for_tty_key(&dir, "ttys042")
            .expect("should resolve existing OMP session from TTY breadcrumb");
        assert_eq!(exact_existing.0, older_id);

        let disc_existing = discover_local_sessions_in_home_inner(
            &dir,
            Some(cwd),
            AgentKind::Omp,
            None,
            &[],
            &[],
            Some(exact_existing),
        );
        assert_eq!(disc_existing.exact_session_id.as_deref(), Some(older_id));
        assert_eq!(
            disc_existing.candidates.first().map(|c| c.id.as_str()),
            Some(older_id)
        );
        assert!(disc_existing.candidates[0].exact_match);

        // TTY ttys042 switches to a brand-new `fresh` session whose `.jsonl` does not exist yet
        std::fs::write(
            tty_dir.join("ttys042"),
            format!("{cwd}\n{}\nfresh\ncwdstat 1 2\n", fresh_path.display()),
        )
        .unwrap();
        let exact_fresh = resolve_omp_session_for_tty_key(&dir, "ttys042")
            .expect("should resolve fresh OMP UUID from filename");
        assert_eq!(exact_fresh.0, fresh_id);

        let disc_fresh = discover_local_sessions_in_home_inner(
            &dir,
            Some(cwd),
            AgentKind::Omp,
            None,
            &[],
            &[],
            Some(exact_fresh),
        );
        assert_eq!(disc_fresh.exact_session_id.as_deref(), Some(fresh_id));
        assert!(crate::agent_chat::select_best_session_candidate(
            &disc_fresh.candidates,
            AgentKind::Omp,
            Some(cwd),
            None,
            disc_fresh.exact_session_id.as_deref(),
            crate::agent_chat::LiveScreenSessionState::Ongoing,
        )
        .is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn ssh_unix_discovery_script_scores_opencode_and_hermes_sqlite_fingerprints() {
        let dir = std::env::temp_dir().join(format!(
            "retty-ssh-sqlite-fp-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let oc_dir = dir.join(".local").join("share").join("opencode");
        let hm_dir = dir.join(".hermes");
        std::fs::create_dir_all(&oc_dir).unwrap();
        std::fs::create_dir_all(&hm_dir).unwrap();

        let cwd = "/Users/zfu/proj/retty";

        // 1. OpenCode SQLite (`opencode.db`) with two sessions in the same CWD
        {
            let conn = rusqlite::Connection::open(oc_dir.join("opencode.db")).unwrap();
            conn.execute_batch(
                "CREATE TABLE session_v2 (
                    id TEXT PRIMARY KEY, parent_id TEXT, title TEXT, directory TEXT,
                    time_updated INTEGER, time_archived INTEGER,
                    tokens_input INTEGER, tokens_output INTEGER
                );
                CREATE TABLE session_part (
                    id TEXT PRIMARY KEY, session_id TEXT, time_created INTEGER, data TEXT
                );",
            )
            .unwrap();
            conn.execute(
                "INSERT INTO session_v2 VALUES (?1, NULL, 'Older OC chat', ?2, 1700000001000, NULL, 100, 50)",
                rusqlite::params!["oc-older", cwd],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO session_v2 VALUES (?1, NULL, 'Newer OC chat', ?2, 1700000009000, NULL, 100, 50)",
                rusqlite::params!["oc-newer", cwd],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO session_part VALUES ('p1', 'oc-older', 10, ?1)",
                rusqlite::params![r#"{"type":"text","text":"Fixing tailscale certificate rotation bug in proxy"}"#],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO session_part VALUES ('p2', 'oc-newer', 20, ?1)",
                rusqlite::params![r#"{"type":"text","text":"Unrelated docker compose refactor discussion"}"#],
            )
            .unwrap();
        }

        // 2. Hermes SQLite (`state.db`) with two active CLI sessions in the same CWD
        {
            let conn = rusqlite::Connection::open(hm_dir.join("state.db")).unwrap();
            conn.execute_batch(
                "CREATE TABLE sessions (
                    id TEXT PRIMARY KEY, title TEXT, cwd TEXT, source TEXT,
                    started_at REAL, ended_at REAL, last_activity_at REAL,
                    archived INTEGER, input_tokens INTEGER, output_tokens INTEGER
                );
                CREATE TABLE messages (
                    id INTEGER PRIMARY KEY AUTOINCREMENT, session_id TEXT,
                    role TEXT, content TEXT, active INTEGER DEFAULT 1
                );",
            )
            .unwrap();
            conn.execute(
                "INSERT INTO sessions VALUES ('hm-older', 'Older Hermes', ?1, 'cli', 1700000001, NULL, 1700000001, 0, 100, 50)",
                rusqlite::params![cwd],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO sessions VALUES ('hm-newer', 'Newer Hermes', ?1, 'cli', 1700000009, NULL, 1700000009, 0, 100, 50)",
                rusqlite::params![cwd],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO messages (session_id, role, content, active) VALUES ('hm-older', 'assistant', 'Verified PS5 sunshine KMS capture wake sequence', 1)",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO messages (session_id, role, content, active) VALUES ('hm-newer', 'assistant', 'Completely different rust macro build note', 1)",
                [],
            )
            .unwrap();
        }

        let run_sh = |hint: &str, fp_json: &str| -> SessionDiscoveryResult {
            use std::io::Write;
            use std::process::{Command, Stdio};
            let mut child = Command::new("sh")
                .args(["-s", "--", cwd, hint, "", fp_json, "[]"])
                .env("HOME", &dir)
                .env_remove("XDG_DATA_HOME")
                .env_remove("HERMES_HOME")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .expect("spawn sh for DISCOVER_SESSIONS_SH");
            child
                .stdin
                .as_mut()
                .unwrap()
                .write_all(DISCOVER_SESSIONS_SH.as_bytes())
                .unwrap();
            let output = child.wait_with_output().unwrap();
            assert!(
                output.status.success(),
                "DISCOVER_SESSIONS_SH failed (hint={hint}): stderr={}",
                String::from_utf8_lossy(&output.stderr)
            );
            let stdout = String::from_utf8_lossy(&output.stdout);
            parse_discovery_json_payload(stdout.trim()).expect("valid discovery JSON")
        };

        let oc_res = run_sh("opencode", r#"["tailscale certificate rotation bug"]"#);
        assert_eq!(
            oc_res.candidates.first().map(|c| c.id.as_str()),
            Some("oc-older"),
            "OpenCode older session matching SQLite fingerprint should rank #1: {:?}",
            oc_res.candidates
        );
        assert!(oc_res.candidates[0].fingerprint_hits >= 1);

        let hm_res = run_sh("hermes", r#"["sunshine kms capture wake sequence"]"#);
        assert_eq!(
            hm_res.candidates.first().map(|c| c.id.as_str()),
            Some("hm-older"),
            "Hermes older session matching SQLite fingerprint should rank #1: {:?}",
            hm_res.candidates
        );
        assert!(hm_res.candidates[0].fingerprint_hits >= 1);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn normalize_tail_for_fingerprints_matches_wrapped_multiline_text() {
        let parts = vec![
            "The host monitor promotes\n  the   first reachable\tbackup endpoint".to_string(),
            "after   2 failed   probes in a row.".to_string(),
        ];
        let normalized = normalize_tail_for_fingerprints(&parts);
        assert!(
            normalized.contains("the host monitor promotes the first reachable backup endpoint after 2 failed probes"),
            "unexpected normalized tail: {normalized:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn discover_sessions_sh_works_via_sh_dash_s_stdin_with_small_cmdline() {
        use std::io::Write;
        use std::process::{Command, Stdio};

        let dir = std::env::temp_dir().join(format!(
            "retty-sh-dash-s-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let cwd_path = dir.join("proj");
        std::fs::create_dir_all(&cwd_path).unwrap();
        let cwd = cwd_path.to_str().unwrap();

        let posix_quote = |s: &str| format!("'{}'", s.replace('\'', "'\"'\"'"));
        let args = [cwd, "claude", "Retty", r#"["verify stdin piping"]"#, "[4242]"];
        let mut remote_cmd = String::from("sh -s --");
        for a in args {
            remote_cmd.push(' ');
            remote_cmd.push_str(&posix_quote(a));
        }
        assert!(
            remote_cmd.len() < 1024,
            "sh -s -- command line must stay tiny (well under Windows 32KB CreateProcessW limit), got {} bytes",
            remote_cmd.len()
        );

        let mut child = Command::new("/bin/sh")
            .args(["-s", "--"])
            .args(args)
            .env("HOME", &dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn /bin/sh -s --");
        let mut stdin_bytes = DISCOVER_SESSIONS_SH.as_bytes().to_vec();
        if !stdin_bytes.ends_with(b"\n") {
            stdin_bytes.push(b'\n');
        }
        child.stdin.as_mut().unwrap().write_all(&stdin_bytes).unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "DISCOVER_SESSIONS_SH via /bin/sh -s -- failed: stderr={}",
            String::from_utf8_lossy(&output.stderr)
        );
        let parsed = parse_discovery_json_payload(String::from_utf8_lossy(&output.stdout).trim())
            .expect("valid discovery JSON payload");
        assert!(parsed.candidates.is_empty());
        assert_eq!(parsed.exact_session_id, None);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn agy_exact_lock_survives_uninspectable_root_ancestor_pid() {
        use std::io::Write;
        use std::process::{Command, Stdio};

        let dir = std::env::temp_dir().join(format!(
            "retty-agy-lsof-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let presence_dir = dir.join("antigravity-cli").join("presence");
        std::fs::create_dir_all(&presence_dir).unwrap();
        let lock_id = "11111111-2222-3333-4444-555555555555";
        let lock_path = presence_dir.join(format!("{lock_id}.lock"));
        let _lock_file = std::fs::OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .open(&lock_path)
            .expect("open mock agy presence lock");

        let self_pid = std::process::id() as i32;
        // Include PID 1 (root-owned launchd/init) so `lsof` exits non-zero (rc=1) on macOS.
        assert_eq!(
            resolve_local_agy_session_for_pids(&[self_pid, 1]).as_deref(),
            Some(lock_id)
        );

        let home_dir = dir.join("home");
        let cwd_dir = dir.join("cwd");
        std::fs::create_dir_all(&home_dir).unwrap();
        std::fs::create_dir_all(&cwd_dir).unwrap();
        let pids_json = format!("[{self_pid},1]");
        let mut child = Command::new("/bin/sh")
            .args([
                "-s",
                "--",
                cwd_dir.to_str().unwrap(),
                "agy",
                "",
                "[]",
                &pids_json,
            ])
            .env("HOME", &home_dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn /bin/sh -s --");
        child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(DISCOVER_SESSIONS_SH.as_bytes())
            .unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "DISCOVER_SESSIONS_SH failed: stderr={}",
            String::from_utf8_lossy(&output.stderr)
        );
        let parsed = parse_discovery_json_payload(String::from_utf8_lossy(&output.stdout).trim())
            .expect("valid discovery JSON");
        assert_eq!(parsed.exact_session_id.as_deref(), Some(lock_id));

        drop(_lock_file);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn quota_cache_preserves_reset_hint_when_followup_scrape_omits_it() {
        let cache = TranscriptTailCache::new();
        cache.store_quota(
            "host-1",
            AgentKind::Agy,
            Some("Gemini Neon (XHigh)"),
            Some("Ultra".into()),
            vec![
                QuotaWindow {
                    label: "5h".into(),
                    used_percent: 6,
                    reset_hint: Some("3h 13m".into()),
                },
                QuotaWindow {
                    label: "7d".into(),
                    used_percent: 26,
                    reset_hint: Some("5d 17h".into()),
                },
            ],
            None,
        );

        // Follow-up scrape omits 7d reset_hint while used_percent > 0: must preserve "5d 17h"
        cache.store_quota(
            "host-1",
            AgentKind::Agy,
            Some("Gemini Neon (XHigh)"),
            Some("Ultra".into()),
            vec![
                QuotaWindow {
                    label: "5h".into(),
                    used_percent: 7,
                    reset_hint: Some("3h 10m".into()),
                },
                QuotaWindow {
                    label: "7d".into(),
                    used_percent: 26,
                    reset_hint: None,
                },
            ],
            None,
        );

        let mut merged = None;
        cache.merge_and_cache_quota(
            "host-1",
            AgentKind::Agy,
            Some("Gemini Neon (XHigh)"),
            &mut merged,
        );
        let windows = merged.expect("cached usage").quota_windows;
        assert_eq!(windows[1].label, "7d");
        assert_eq!(windows[1].reset_hint.as_deref(), Some("5d 17h"));

        // Freshly reset 0% window clears stale reset_hint
        cache.store_quota(
            "host-1",
            AgentKind::Agy,
            Some("Gemini Neon (XHigh)"),
            Some("Ultra".into()),
            vec![QuotaWindow {
                label: "7d".into(),
                used_percent: 0,
                reset_hint: None,
            }],
            None,
        );
        let mut reset_merged = None;
        cache.merge_and_cache_quota(
            "host-1",
            AgentKind::Agy,
            Some("Gemini Neon (XHigh)"),
            &mut reset_merged,
        );
        assert_eq!(reset_merged.unwrap().quota_windows[0].reset_hint, None);
    }

    #[test]
    fn compressed_unix_ssh_command_stays_well_under_windows_limit_and_runs() {
        let remote_cmd = Backend::build_unix_ssh_remote_command(
            DISCOVER_SESSIONS_SH,
            &["/tmp", "agy", "", "[]", "[]"],
            true,
        );
        assert!(
            remote_cmd.len() < 16_000,
            "compressed remote_cmd must stay well below Windows 32KB CreateProcessW limit, got {} chars",
            remote_cmd.len()
        );
        #[cfg(unix)]
        {
            let out = std::process::Command::new("sh")
                .arg("-c")
                .arg(&remote_cmd)
                .output()
                .expect("failed to run compressed unix command");
            assert!(
                out.status.success(),
                "compressed command failed: rc={:?} stderr={}",
                out.status.code(),
                String::from_utf8_lossy(&out.stderr)
            );
            let parsed: serde_json::Value =
                serde_json::from_slice(&out.stdout).expect("stdout must be valid JSON");
            assert!(parsed.get("candidates").and_then(|v| v.as_array()).is_some());
        }
    }

    #[test]
    fn windows_ps_ssh_command_uses_encoded_for_small_and_dollar_free_gzip_for_large() {
        let small = Backend::build_windows_ps_ssh_command("Write-Output 'hi'");
        assert!(
            small.contains("-EncodedCommand "),
            "small PS script should use -EncodedCommand: {small}"
        );

        let large_script = format!(
            "# header\n{}\nWrite-Output 'ok'\n",
            (0..350)
                .map(|i| format!("$v{i} = 'line_{i}_payload_for_compression_test'"))
                .collect::<Vec<_>>()
                .join("\n")
        );
        assert!(large_script.len() > 12_000);
        let large = Backend::build_windows_ps_ssh_command(&large_script);
        assert!(
            large.contains("-Command \""),
            "large PS script should use gzip -Command wrapper"
        );
        assert!(
            large.len() < 8_000,
            "large PS script wrapper must fit under cmd.exe 8191-char limit, got {}",
            large.len()
        );
        assert!(
            !large.contains('$'),
            "compressed PS wrapper must be dollar-free for PowerShell DefaultShell compatibility"
        );
    }

    #[test]
    fn pane_binding_invalidation_catches_late_pids_late_cwd_and_cwd_conflict() {
        let cache = TranscriptTailCache::with_storage_path(None);
        let h = "host-mbp";
        let b = "block-retty";
        let ros_path = "/tmp/508b403a.jsonl";
        let retty_path = "/tmp/6ddbb913.jsonl";

        // 1. Initial binding before PIDs or CWD arrived
        assert!(!cache.evaluate_pane_binding_invalidation(h, b, &[], None, None));
        cache.record_pane_auto_binding(
            h,
            b,
            Some("508b403a"),
            Some(ros_path),
            Some("/Users/zfu/Downloads/ros"),
            &[],
            None,
            false,
        );

        // 2. PIDs arrive later (`[] -> [34851]`): MUST invalidate pre-PID binding!
        assert!(
            cache.evaluate_pane_binding_invalidation(h, b, &[34851], None, Some(ros_path)),
            "late-arriving PIDs must invalidate a pre-PID binding"
        );

        // 3. Re-bound with PIDs but still without CWD; then CWD arrives (`None -> Some(retty)`): MUST invalidate!
        cache.record_pane_auto_binding(
            h,
            b,
            Some("508b403a"),
            Some(ros_path),
            Some("/Users/zfu/Downloads/ros"),
            &[34851],
            None,
            false,
        );
        assert!(
            cache.evaluate_pane_binding_invalidation(
                h,
                b,
                &[34851],
                Some("/Users/zfu/proj/android_proj/retty"),
                Some(ros_path),
            ),
            "late-arriving CWD must invalidate a pre-CWD binding"
        );

        // 4. Bound with matching CWD & exact PID: overlapping PID + same CWD stays valid!
        cache.record_pane_auto_binding(
            h,
            b,
            Some("6ddbb913"),
            Some(retty_path),
            Some("/Users/zfu/proj/android_proj/retty"),
            &[34851],
            Some("/Users/zfu/proj/android_proj/retty"),
            true,
        );
        assert!(cache.is_binding_exact_pid(h, b, retty_path));
        assert!(!cache.evaluate_pane_binding_invalidation(
            h,
            b,
            &[34851, 7369],
            Some("/Users/zfu/proj/android_proj/retty/"),
            Some(retty_path),
        ));

        // 5. Non-exact binding whose transcript CWD conflicts with pane CWD: MUST invalidate!
        let b2 = "block-conflict";
        cache.record_pane_auto_binding(
            h,
            b2,
            Some("508b403a"),
            Some(ros_path),
            Some("/Users/zfu/Downloads/ros"),
            &[34851],
            Some("/Users/zfu/proj/android_proj/retty"),
            false,
        );
        assert!(
            cache.evaluate_pane_binding_invalidation(
                h,
                b2,
                &[34851],
                Some("/Users/zfu/proj/android_proj/retty"),
                Some(ros_path),
            ),
            "non-exact binding with conflicting transcript CWD must invalidate"
        );

        // 6. Pane changes directory `/a -> /b`: MUST invalidate!
        assert!(
            cache.evaluate_pane_binding_invalidation(
                h,
                b,
                &[34851],
                Some("/Users/zfu/Downloads/ros"),
                Some(retty_path),
            ),
            "pane directory change must invalidate auto-binding"
        );
    }
}
