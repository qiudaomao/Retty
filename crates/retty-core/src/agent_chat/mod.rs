//! Hybrid native Agent Chat engine for Retty (`retty-core::agent_chat`).
//!
//! Architecture:
//! - Unified normalized model ([`model`]) shared by iOS, Android, and Desktop (GPUI).
//! - Pluggable driver abstraction ([`AgentChatDriverKind`]):
//!   - **Phase 1 (`TranscriptPty`):** Zero-install live tailing of Claude Code, Codex,
//!     and Antigravity (`agy`) JSONL transcripts over existing `local://`, `herdr-core`,
//!     and `ssh://` transports, with prompt submission via the underlying PTY.
//!   - **Phase 2 (`Acp`):** Pluggable Agent Client Protocol (JSON-RPC 2.0) driver using
//!     the exact same conversation model and UI views.

pub mod model;
pub mod models;
pub mod parser;
pub mod remote;

use crate::state::host::{program_name, BlockMeta};
pub use model::{
    AgentApprovalOption, AgentChatCapabilities, AgentChatDriverKind, AgentConversationSnapshot,
    AgentImageRef, AgentKind, AgentModelCatalog, AgentModelEffortVariant, AgentModelOption,
    AgentPendingApproval, AgentSessionCandidate, AgentTaskItem, AgentTaskStatus, AgentToolCall,
    AgentTurn, AgentUsageSummary, QuotaWindow, SlashCommandKind, SlashCommandSpec, TimelineBlock,
    ToolCategory, TurnWorkSummary,
};
pub use models::{list_agent_models, switch_agent_model};
pub use parser::{
    detect_agent_from_jsonl, extract_image_refs_from_markdown, format_duration, parse_transcript,
};
pub use remote::{
    discover_host_sessions, discover_host_sessions_for_pane, encode_thumbnail_jpeg,
    fetch_transcript_snapshot, fetch_transcript_snapshot_with_options, list_workspace_files,
    paths_match_cwd, resolve_local_agy_session_for_pids, resolve_local_claude_session_for_pids,
    resolve_local_omp_session_for_pids, SessionDiscoveryResult, TranscriptTailCache,
};

/// A workspace file candidate surfaced by `@` file-mention autocomplete in Agent Chat.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct FileMentionCandidate {
    /// Relative POSIX path from the pane's working directory (e.g. `src/ui/workspace/panes.rs`).
    pub path: String,
    /// Final component (e.g. `panes.rs`).
    pub name: String,
    /// Relative parent directory (empty for root-level files).
    pub parent: String,
}

/// Detect an active trailing `@query` file mention token in a chat composer draft.
/// Returns `(at_byte_index, query_without_at)` only when `@` starts a token (at start of string
/// or preceded by whitespace / opening punctuation), avoiding false triggers on email addresses.
pub fn active_at_mention(draft: &str) -> Option<(usize, &str)> {
    let mut at_idx: Option<usize> = None;
    for (idx, ch) in draft.char_indices().rev() {
        if ch == '@' {
            let prev_ok = if idx == 0 {
                true
            } else {
                draft[..idx]
                    .chars()
                    .next_back()
                    .is_some_and(|p| p.is_whitespace() || matches!(p, '(' | '[' | '{' | '"' | '\'' | '`'))
            };
            if prev_ok {
                at_idx = Some(idx);
            }
            break;
        }
        if ch.is_whitespace() {
            break;
        }
    }
    let idx = at_idx?;
    let query = &draft[idx + 1..];
    if query.contains('\n') || query.contains('\r') {
        return None;
    }
    Some((idx, query))
}

/// Replace an active `@query` span at `at_byte_idx` with `@rel_path ` (quoting if whitespace).
pub fn format_at_mention_replacement(draft: &str, at_byte_idx: usize, rel_path: &str) -> String {
    let prefix = if at_byte_idx <= draft.len() && draft.is_char_boundary(at_byte_idx) {
        &draft[..at_byte_idx]
    } else {
        draft
    };
    if rel_path.chars().any(char::is_whitespace) {
        format!("{prefix}@\"{rel_path}\" ")
    } else {
        format!("{prefix}@{rel_path} ")
    }
}

/// Rank and filter relative workspace paths for `@query` file-mention autocomplete.
pub fn filter_file_mentions(
    files: &[String],
    query: &str,
    limit: usize,
) -> Vec<FileMentionCandidate> {
    if limit == 0 || files.is_empty() {
        return Vec::new();
    }
    let q = query.trim().trim_start_matches("./").to_ascii_lowercase();
    let mut scored: Vec<(i32, usize, &String)> = Vec::new();

    for path in files {
        let depth = path.bytes().filter(|&b| b == b'/').count();
        if q.is_empty() {
            scored.push((0, depth, path));
            continue;
        }
        let low = path.to_ascii_lowercase();
        let name_low = low.rsplit('/').next().unwrap_or(&low);
        let score = if name_low == q {
            1000
        } else if name_low.starts_with(&q) {
            850 - (name_low.len().min(80) as i32)
        } else if let Some(pos) = name_low.find(&q) {
            650 - (pos.min(80) as i32) - (name_low.len().min(80) as i32)
        } else if let Some(pos) = low.find(&q) {
            450 - (pos.min(120) as i32) - (depth.min(20) as i32 * 5)
        } else if let Some(span) = fuzzy_subsequence_span(&low, &q) {
            250 - (span.min(180) as i32) - (depth.min(20) as i32 * 4)
        } else {
            continue;
        };
        scored.push((score, depth, path));
    }

    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)).then_with(|| a.2.cmp(b.2)));
    scored.truncate(limit);
    scored
        .into_iter()
        .map(|(_, _, p)| {
            let (parent, name) = match p.rsplit_once('/') {
                Some((dir, file)) => (dir.to_string(), file.to_string()),
                None => (String::new(), p.clone()),
            };
            FileMentionCandidate {
                path: p.clone(),
                name,
                parent,
            }
        })
        .collect()
}

fn fuzzy_subsequence_span(haystack: &str, needle: &str) -> Option<usize> {
    let mut n_chars = needle.chars();
    let mut target = n_chars.next()?;
    let mut first_pos: Option<usize> = None;
    for (idx, ch) in haystack.char_indices() {
        if ch == target {
            if first_pos.is_none() {
                first_pos = Some(idx);
            }
            match n_chars.next() {
                Some(next) => target = next,
                None => return Some(idx - first_pos.unwrap_or(0)),
            }
        }
    }
    None
}

fn is_generic_runtime_process(raw: &str) -> bool {
    let trimmed = raw.trim().trim_start_matches('-');
    let base = trimmed
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(trimmed)
        .to_ascii_lowercase();
    let base = base.strip_suffix(".exe").unwrap_or(&base);
    base == "python"
        || base.starts_with("python2")
        || base.starts_with("python3")
        || matches!(
            base,
            "node"
                | "nodejs"
                | "bun"
                | "deno"
                | "pypy"
                | "pypy3"
                | "ruby"
                | "perl"
                | "env"
                | "npx"
                | "uv"
                | "tsx"
                | "java"
                | "javaw"
                | "dotnet"
        )
}

/// Detect whether a terminal pane is currently running a supported AI coding agent
/// (Claude Code, Codex, Antigravity `agy`, OpenCode, Hermes, OMP, or Pi) in its live foreground
/// process tree from its `BlockMeta`.
pub fn detect_pane_agent(meta: Option<&BlockMeta>) -> AgentKind {
    let Some(m) = meta else {
        return AgentKind::Unknown;
    };
    if m.exited {
        return AgentKind::Unknown;
    }

    // 1. Direct foreground process / invoked path / argv0 / script match.
    for candidate in [
        m.process.as_deref(),
        m.invoked_path.as_deref(),
        m.argv0.as_deref(),
        m.script.as_deref(),
    ]
    .into_iter()
    .flatten()
    {
        let k = AgentKind::parse_hint(candidate);
        if k != AgentKind::Unknown {
            return k;
        }
    }

    // 2. Live-tree OSC 7501 status records (filters out stale/dead-owner status records after exit).
    for st in &m.statuses {
        if !m.status_belongs_to_live_tree(st) {
            continue;
        }
        if let Some(app) = st.effective_app.as_deref().or(st.app.as_deref()) {
            let k = AgentKind::parse_hint(app);
            if k != AgentKind::Unknown {
                return k;
            }
        }
    }

    // 3. Live ancestor processes (e.g., an agent running a child `zsh`/`git` tool command).
    for anc in &m.ancestor_names {
        let k = AgentKind::parse_hint(anc);
        if k != AgentKind::Unknown {
            return k;
        }
    }

    // 4. When the live foreground process is known and is NOT a generic runtime wrapper
    //    (e.g., it is `zsh`, `bash`, `vim`, `nvim`, `ssh`, `git`, `cargo`, `less`), do NOT
    //    fall back to stale OSC terminal titles left behind by a previously exited agent.
    if let Some(proc_raw) = m.process.as_deref().filter(|s| !s.trim().is_empty()) {
        if !is_generic_runtime_process(proc_raw) {
            return AgentKind::Unknown;
        }
    }

    // 5. Fallback for generic runtime wrappers (`node`, `python3`, `bun`, etc.) or missing process info.
    let prog = program_name(Some(m));
    let k = AgentKind::parse_hint(&prog);
    if k != AgentKind::Unknown {
        return k;
    }
    AgentKind::parse_hint(&m.title)
}

fn detect_agent_in_slice(low: &str) -> AgentKind {
    if low.contains("antigravity")
        || low.contains("gemini 4")
        || low.contains("gemini neon")
        || low.contains("gemini carbon")
        || low.contains("gemini helium")
        || low.contains("gemini hydrogen")
        || (low.contains("orchestrator") && low.contains("esc to cancel"))
        || low.contains("agy ")
    {
        return AgentKind::Agy;
    }
    if low.contains("claude code") || low.contains("claude-sonnet") || low.contains("claude-opus") {
        return AgentKind::Claude;
    }
    if low.contains("openai codex") || low.contains("codex cli") || low.contains("gpt-5-codex") {
        return AgentKind::Codex;
    }
    if low.contains("oh-my-pi") || low.contains("oh my pi") || low.contains("omp/") {
        return AgentKind::Omp;
    }
    if low.contains("pi-coding-agent") || (low.contains("π") && low.contains("/tree")) {
        return AgentKind::Pi;
    }
    if low.contains("opencode") || (low.contains("ctrl+x") && low.contains("commands")) {
        return AgentKind::OpenCode;
    }
    if low.contains("hermes agent")
        || low.contains("hermes-agent")
        || low.contains("nous research")
        || (low.contains("hermes") && (low.contains("/reasoning") || low.contains("/compress")))
    {
        return AgentKind::Hermes;
    }
    AgentKind::Unknown
}

/// Fallback agent detector inspecting the pane's live terminal screen text when `BlockMeta`
/// reports a generic wrapper process (e.g. `node`, `zsh`, or a versioned binary).
/// Inspects the bottom TUI status/footer lines FIRST so code/logs printed inside the conversation
/// cannot hijack detection of the active foreground agent.
pub fn detect_agent_from_screen(plain_text: &str) -> AgentKind {
    let footer_lines: Vec<&str> = plain_text
        .lines()
        .rev()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .take(8)
        .collect();
    if !footer_lines.is_empty() {
        let footer_low = footer_lines.join("\n").to_ascii_lowercase();
        let footer_kind = detect_agent_in_slice(&footer_low);
        if footer_kind != AgentKind::Unknown {
            return footer_kind;
        }
    }
    let low = plain_text.to_ascii_lowercase();
    detect_agent_in_slice(&low)
}

/// Live terminal screen state for auto-binding an unbound Agent Chat pane.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LiveScreenSessionState {
    /// The live terminal clearly shows a freshly launched (or freshly `/clear`ed)
    /// agent with NO conversation turns yet — MUST NOT auto-bind to any old transcript.
    FreshEmpty,
    /// The agent's startup welcome banner is STILL visible at the top of the screen,
    /// with some post-banner content below it (e.g., user just sent their 1st prompt).
    /// Only auto-bind to a candidate with verified content overlap (`fingerprint_hits > 0`)
    /// or an exact OS-level PID match.
    StartupWithContent,
    /// Normal ongoing conversation (welcome banner scrolled away or resumed session),
    /// or insufficient screen info to classify as fresh.
    Ongoing,
}

/// Extract live OS PIDs associated with the running agent in this pane, ordered from most
/// specific (alive status owner matching `agent`, matching foreground process, matching
/// ancestor process) to fallback foreground/ancestor PIDs.
pub fn extract_pane_agent_pids(meta: Option<&BlockMeta>, agent: AgentKind) -> Vec<i32> {
    let Some(m) = meta else {
        return Vec::new();
    };
    let mut out: Vec<i32> = Vec::new();
    let mut push_unique = |pid: i32| {
        if pid > 0 && !out.contains(&pid) {
            out.push(pid);
        }
    };

    // 1. Alive Rex status owners matching this agent kind
    for st in &m.statuses {
        if let Some(ref owner) = st.owner {
            if owner.pid > 0 && m.status_belongs_to_live_tree(st) {
                let owner_kind = AgentKind::parse_hint(&owner.name);
                let app_kind = st
                    .effective_app
                    .as_deref()
                    .or(st.app.as_deref())
                    .map(AgentKind::parse_hint)
                    .unwrap_or(AgentKind::Unknown);
                if agent == AgentKind::Unknown || owner_kind == agent || app_kind == agent {
                    push_unique(owner.pid);
                }
            }
        }
    }

    // 2. Live foreground PID when foreground matches this agent kind
    if let Some(fg_pid) = m.foreground_pid.filter(|&p| p > 0) {
        let fg_matches = agent == AgentKind::Unknown
            || [
                m.process.as_deref(),
                m.argv0.as_deref(),
                m.invoked_path.as_deref(),
                m.script.as_deref(),
            ]
            .into_iter()
            .flatten()
            .any(|s| AgentKind::parse_hint(s) == agent);
        if fg_matches {
            push_unique(fg_pid);
        }
    }

    // 3. Ancestor PIDs whose name matches this agent kind (e.g. `claude`/`agy` running a child tool)
    for (idx, &pid) in m.ancestor_pids.iter().enumerate() {
        if pid > 0 {
            let matches_name = m
                .ancestor_names
                .get(idx)
                .is_some_and(|n| agent == AgentKind::Unknown || AgentKind::parse_hint(n) == agent);
            if matches_name {
                push_unique(pid);
            }
        }
    }

    // 4. Fallback: any remaining live foreground & ancestor PIDs (wrapper binaries like `node`, versioned bins)
    if let Some(fg_pid) = m.foreground_pid.filter(|&p| p > 0) {
        push_unique(fg_pid);
    }
    for &pid in &m.ancestor_pids {
        push_unique(pid);
    }

    out
}

fn is_trust_or_onboarding_line(low: &str) -> bool {
    low.contains("do you trust the files in this folder")
        || low.contains("yes, i trust this folder")
        || low.contains("quick safety check")
        || (low.contains("trust this folder") && low.contains("proceed"))
}

fn trim_box_borders(raw: &str) -> &str {
    raw.trim_matches(|c: char| {
        matches!(
            c,
            '│' | '┃' | '║' | '┌' | '┐' | '└' | '┘' | '╭' | '╮' | '╰' | '╯' | '─' | '═' | ' ' | '\t'
        )
    })
    .trim()
}

fn is_startup_banner_anchor_line(raw: &str, low: &str, agent: AgentKind) -> bool {
    let _ = agent;
    // Claude Code mascot blocks (boxed or unboxed 2.x compact banner)
    if raw.contains("▐▛███▜▌")
        || raw.contains("▝▜█████▛▘")
        || raw.contains("▘▘ ▝▝")
        || raw.contains("▘▘▝▝")
    {
        return true;
    }
    // Pi half-block logo / compact header
    if (raw.contains("▀▀█") && low.contains(" v"))
        || (raw.contains("█▀") && low.contains("clear/exit") && low.contains("commands"))
    {
        return true;
    }
    low.contains("claude code v")
        || low.contains("welcome back")
        || low.contains("welcome to claude")
        || low.contains("tips for getting started")
        || low.contains("recent activity")
        || low.contains("no recent activity")
        || low.contains("/resume for more")
        || low.contains("run /init to create")
        || low.contains("openai codex (v")
        || low.contains("openai codex v")
        || low.contains("to get started, describe a task")
        || low.contains("welcome to opencode")
        || low.contains("hermes agent")
        || low.contains("welcome to hermes")
        || low.contains("nous research · hermes")
        || low.contains("oh my pi")
        || low.contains("pi can explain its own features")
        || low.contains("show full startup help")
        || (low.starts_with("pi v")
            && low.as_bytes().get(4).is_some_and(u8::is_ascii_digit))
        || (low.contains("antigravity") && (low.contains("google ai") || low.contains("v1.") || low.contains("v0.")))
}

fn is_transient_startup_notice(raw: &str, low: &str) -> bool {
    let stripped = trim_box_borders(raw);
    if stripped.is_empty() || is_composer_divider(raw) {
        return true;
    }
    if stripped.chars().all(|c| !c.is_alphanumeric() && !is_cjk_char(c)) {
        return true;
    }
    low.starts_with("tip:")
        || low.starts_with("tips:")
        || low.starts_with("update available")
        || low.starts_with("using ") && low.contains("claude.md")
        || low.starts_with("loaded ") && low.contains("claude.md")
        || low.contains("mcp server")
        || low.contains("/release-notes")
        || low.contains("what's new")
        || low.contains("type /help")
        || low.contains("/help for commands")
        || low.contains("welcome to hermes")
        || low.contains("commits behind")
        || low.contains("pi can explain its own features")
        || low.contains("show full startup help")
        || low.starts_with("model scope:")
        || (low.contains("clear/exit") && low.contains("/ commands"))
        || low.contains("to cycle thinking level")
        || low.contains("to cycle models")
        || low.contains("to expand tools")
        || low.contains("to queue follow-up")
        || low.contains("drop files to attach")
        || low.starts_with("[context]")
        || low.starts_with("[skills]")
        || low.starts_with("[extensions]")
        || low.starts_with("[prompts]")
        || low.starts_with("[themes]")
        || low.contains("/model to change")
        || low.contains("ask codex to do anything")
        || low.starts_with("model:")
        || low.starts_with("directory:")
        || low.starts_with("provider:")
        || (low.contains("tab agents") && low.contains("commands"))
        || low.contains("ctrl+p commands")
        || low == "new session"
        || low.contains("press ctrl")
        || low.contains("run /init")
        || low.contains("/resume for more")
        || low.contains("no recent activity")
        || low.contains("claude max")
        || low.contains("claude pro")
        || low.contains("api usage billing")
        || low.contains("google ai ultra")
        || low.contains("google ai pro")
        || low.starts_with("~/")
        || low.starts_with("/users/")
        || low.starts_with("/home/")
        || is_generic_tui_boilerplate(low)
}

fn is_clear_command_or_output(raw: &str, low: &str) -> bool {
    if let Some(rest) = strip_prompt_prefix(raw) {
        let cmd = rest.trim().to_ascii_lowercase();
        if cmd == "/clear" || cmd == "/new" || cmd == "/reset" {
            return true;
        }
    }
    let clean = low
        .trim_start_matches(|c: char| matches!(c, '⎿' | '└' | '╰' | '●' | '⏺' | '•' | ' '))
        .trim();
    clean == "(no content)"
        || clean.starts_with("cleared conversation")
        || clean.starts_with("conversation cleared")
        || clean.starts_with("started new session")
        || clean.starts_with("started a new session")
        || clean.starts_with("new session started")
}

fn is_pre_banner_chrome(raw: &str, low: &str) -> bool {
    is_transient_startup_notice(raw, low) || is_clear_command_or_output(raw, low)
}

fn is_visual_startup_banner_line(raw: &str, low: &str) -> bool {
    raw.contains("▐▛███▜▌")
        || raw.contains("▝▜█████▛▘")
        || raw.contains("▘▘ ▝▝")
        || raw.contains("▘▘▝▝")
        || (raw.contains("▀▀█") && low.contains(" v"))
        || (raw.contains("█▀") && low.contains("clear/exit") && low.contains("commands"))
}

fn is_unboxed_startup_banner_line(raw: &str, agent: AgentKind) -> bool {
    let clean = trim_box_borders(raw).to_ascii_lowercase();
    if clean.is_empty() || clean.ends_with('?') || clean.ends_with('？') {
        return false;
    }
    let allow = |k: AgentKind| agent == AgentKind::Unknown || agent == k;
    (allow(AgentKind::Claude)
        && (clean.starts_with("claude code v") || clean.starts_with("welcome to claude")))
        || (allow(AgentKind::Codex)
            && (clean.starts_with("openai codex (v")
                || clean.starts_with("openai codex v")
                || clean.starts_with("to get started, describe a task")))
        || (allow(AgentKind::OpenCode) && clean.starts_with("welcome to opencode"))
        || (allow(AgentKind::Hermes)
            && (clean == "hermes agent"
                || clean.starts_with("hermes agent v")
                || clean.starts_with("welcome to hermes")
                || clean.starts_with("nous research · hermes")))
        || ((allow(AgentKind::Omp) || allow(AgentKind::Pi))
            && (clean.starts_with("oh my pi")
                || clean.starts_with("pi can explain its own features")
                || clean.starts_with("show full startup help")
                || (clean.starts_with("pi v")
                    && clean.as_bytes().get(4).is_some_and(u8::is_ascii_digit))))
        || (allow(AgentKind::Agy)
            && clean.starts_with("antigravity")
            && (clean.contains("google ai") || clean.contains("v1.") || clean.contains("v0.")))
}

fn is_agent_turn_marker_line(raw: &str, low: &str) -> bool {
    let t = raw.trim();
    if t.starts_with('●') || t.starts_with('⏺') {
        return true;
    }
    strip_prompt_prefix(t).is_some_and(|rest| {
        let r = rest.trim();
        !r.is_empty() && !is_prompt_placeholder(r) && !is_clear_command_or_output(t, low)
    })
}

struct LiveScreenAnalysis {
    state: LiveScreenSessionState,
    composer_start: usize,
    banner_end: Option<usize>,
}

fn analyze_live_agent_screen(lines: &[&str], agent: AgentKind) -> LiveScreenAnalysis {
    if lines.is_empty() {
        return LiveScreenAnalysis {
            state: LiveScreenSessionState::Ongoing,
            composer_start: 0,
            banner_end: None,
        };
    }

    // 1. First-run trust / security prompt -> brand-new unstarted agent.
    // Only treat as a real trust modal when the screen is short and has no conversation turns above it,
    // so quoting/discussing trust prompts inside an ongoing chat never classifies as FreshEmpty.
    if lines.len() <= 24 {
        if let Some(trust_idx) = lines
            .iter()
            .position(|l| is_trust_or_onboarding_line(&l.to_ascii_lowercase()))
        {
            let has_prior_conversation = lines[..trust_idx].iter().any(|l| {
                let t = l.trim();
                let low = t.to_ascii_lowercase();
                if t.starts_with('●') || t.starts_with('⏺') || strip_prompt_prefix(t).is_some() {
                    return true;
                }
                !(is_pre_banner_chrome(t, &low)
                    || is_trust_or_onboarding_line(&low)
                    || is_startup_banner_anchor_line(t, &low, agent)
                    || is_composer_divider(t)
                    || t.starts_with('╭')
                    || t.starts_with('┌')
                    || t.starts_with('╰')
                    || t.starts_with('└')
                    || t.starts_with('│')
                    || t.starts_with('┃'))
            });
            if !has_prior_conversation {
                return LiveScreenAnalysis {
                    state: LiveScreenSessionState::FreshEmpty,
                    composer_start: lines.len(),
                    banner_end: Some(lines.len()),
                };
            }
        }
    }

    // 2. Locate the bottom composer region (`composer_start`)
    let mut composer_start: Option<usize> = None;
    let tail_start = lines.len().saturating_sub(18);
    let tail = &lines[tail_start..];
    let div_indices: Vec<usize> = tail
        .iter()
        .enumerate()
        .filter_map(|(i, l)| is_composer_divider(l).then_some(tail_start + i))
        .collect();
    if div_indices.len() >= 2 {
        for pair in div_indices.windows(2).rev() {
            let (top, bot) = (pair[0], pair[1]);
            if lines[top + 1..bot]
                .iter()
                .any(|l| strip_prompt_prefix(l).is_some())
            {
                composer_start = Some(top);
                break;
            }
        }
        // Pi / OMP empty composers have two adjacent dividers near the bottom (blank lines filtered out)
        // or only placeholder text between them without a `❯` prefix.
        if composer_start.is_none() {
            let min_top = lines.len().saturating_sub(8);
            for pair in div_indices.windows(2).rev() {
                let (top, bot) = (pair[0], pair[1]);
                if top >= min_top
                    && (top + 1 == bot
                        || lines[top + 1..bot]
                            .iter()
                            .all(|l| is_prompt_placeholder(trim_box_borders(l))))
                {
                    composer_start = Some(top);
                    break;
                }
            }
        }
    }
    if composer_start.is_none() {
        // Single divider directly above a bottom prompt line, or unprefixed OpenCode / Codex placeholder
        let search_start = lines.len().saturating_sub(10);
        for i in (search_start..lines.len()).rev() {
            if let Some(rest) = strip_prompt_prefix(lines[i]) {
                if i > 0 && is_composer_divider(lines[i - 1]) {
                    composer_start = Some(i - 1);
                    break;
                }
                if is_prompt_placeholder(rest) {
                    composer_start = Some(i);
                    break;
                }
            }
            let clean = trim_box_borders(lines[i]).to_ascii_lowercase();
            if clean.starts_with("ask anything") || clean.starts_with("ask codex to do anything") {
                if i > 0
                    && (is_composer_divider(lines[i - 1])
                        || lines[i - 1].starts_with('╭')
                        || lines[i - 1].starts_with('┌'))
                {
                    composer_start = Some(i - 1);
                } else {
                    composer_start = Some(i);
                }
                break;
            }
        }
    }

    let eff_composer_start = composer_start.unwrap_or(lines.len());
    let above = &lines[..eff_composer_start];

    // 3. Look for a boxed or unboxed startup welcome banner in `above`
    let mut banner_end: Option<usize> = None;

    // 3a. Boxed startup welcome banner (`╭`/`┌` ... `╰`/`└`).
    // Allow harmless shell scrollback before the banner, but stop as soon as an agent turn starts
    // so quoted boxes inside an ongoing conversation never hijack session state.
    let mut i = 0usize;
    while i < above.len() {
        let l = above[i];
        let low = l.to_ascii_lowercase();
        if is_agent_turn_marker_line(l, &low) {
            break;
        }
        if l.starts_with('╭') || l.starts_with('┌') {
            if let Some(rel_close) = above[i + 1..]
                .iter()
                .position(|cl| (cl.starts_with('╰') || cl.starts_with('└')) && cl.contains('─'))
            {
                let close_idx = i + 1 + rel_close;
                let has_anchor = above[i..=close_idx]
                    .iter()
                    .any(|bl| is_startup_banner_anchor_line(bl, &bl.to_ascii_lowercase(), agent));
                if has_anchor {
                    banner_end = Some(close_idx + 1);
                    i = close_idx + 1;
                    continue;
                }
            }
        }
        i += 1;
    }

    // 3b. Unboxed / compact startup welcome banner (e.g. Claude Code 2.1.x mascot + version + cwd).
    // Pass 1 matches unmistakable visual mascot/logo lines (safe even after shell scrollback,
    // stopping on the first agent turn marker). Pass 2 matches plain-text anchors only in the
    // leading startup prefix so mentions of "Welcome back", "Claude Code v...", "Antigravity v0...",
    // or "Hermes Agent" inside an ongoing chat never trigger FreshEmpty or StartupWithContent.
    if banner_end.is_none() {
        let mut last_anchor: Option<usize> = None;
        for (idx, &l) in above.iter().enumerate() {
            let low = l.to_ascii_lowercase();
            if is_agent_turn_marker_line(l, &low) {
                break;
            }
            if is_visual_startup_banner_line(l, &low) {
                last_anchor = Some(idx);
            }
        }
        if last_anchor.is_none() {
            for (idx, &l) in above.iter().enumerate() {
                let low = l.to_ascii_lowercase();
                if !is_agent_turn_marker_line(l, &low)
                    && !l.starts_with('•')
                    && !l.starts_with("- ")
                    && !l.starts_with("* ")
                    && is_unboxed_startup_banner_line(l, agent)
                {
                    last_anchor = Some(idx);
                } else if is_pre_banner_chrome(l, &low)
                    || trim_box_borders(l).is_empty()
                    || l.starts_with('╭')
                    || l.starts_with('┌')
                    || l.starts_with('╰')
                    || l.starts_with('└')
                {
                    continue;
                } else {
                    break;
                }
            }
        }
        if let Some(anchor_idx) = last_anchor {
            let mut end = anchor_idx + 1;
            // Absorb immediate trailing startup metadata lines (model/plan, cwd, tips, etc.)
            while end < above.len() && end <= anchor_idx + 4 {
                let low = above[end].to_ascii_lowercase();
                if is_transient_startup_notice(above[end], &low)
                    || is_startup_banner_anchor_line(above[end], &low, agent)
                {
                    end += 1;
                } else {
                    break;
                }
            }
            banner_end = Some(end);
        }
    }

    // 4. Inspect lines after the startup banner (or all of `above` if no banner)
    if let Some(b_end) = banner_end {
        let post_banner = &above[b_end..];
        let has_real_content = post_banner.iter().any(|l| {
            let low = l.to_ascii_lowercase();
            !is_transient_startup_notice(l, &low) && !is_clear_command_or_output(l, &low)
        });
        return LiveScreenAnalysis {
            state: if has_real_content {
                LiveScreenSessionState::StartupWithContent
            } else {
                LiveScreenSessionState::FreshEmpty
            },
            composer_start: eff_composer_start,
            banner_end: Some(b_end),
        };
    }

    // 5. No startup banner visible: check for freshly `/clear`ed screen or completely empty above-composer
    if composer_start.is_some() {
        let substantive: Vec<&str> = above
            .iter()
            .copied()
            .filter(|l| {
                let low = l.to_ascii_lowercase();
                !is_transient_startup_notice(l, &low)
            })
            .collect();
        if substantive.is_empty()
            || substantive
                .iter()
                .all(|l| is_clear_command_or_output(l, &l.to_ascii_lowercase()))
        {
            return LiveScreenAnalysis {
                state: LiveScreenSessionState::FreshEmpty,
                composer_start: eff_composer_start,
                banner_end: None,
            };
        }
    }

    LiveScreenAnalysis {
        state: LiveScreenSessionState::Ongoing,
        composer_start: eff_composer_start,
        banner_end: None,
    }
}

/// Classify a live `libghostty-vt` screen into `FreshEmpty`, `StartupWithContent`, or `Ongoing`
/// so brand-new / empty / freshly `/clear`ed agent sessions never cross-bind to old chat transcripts.
pub fn classify_live_agent_screen(plain_text: &str, agent: AgentKind) -> LiveScreenSessionState {
    let lines: Vec<&str> = plain_text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    analyze_live_agent_screen(&lines, agent).state
}

/// Select the best discovered transcript candidate for a pane without cross-binding
/// brand-new or mismatched sessions.
///
/// Priority:
/// 1. Explicit user-requested `session_id`
/// 2. Deterministic OS-level `exact_pid_session_id` (e.g. `~/.claude/sessions/<pid>.json`
///    or Antigravity `presence/<uuid>.lock` FD) — if set and not on disk yet, returns `None`!
/// 3. `FreshEmpty` live screen -> returns `None`
/// 4. `StartupWithContent` -> requires verified `fingerprint_hits > 0`
/// 5. `Ongoing` -> prefers `exact_match`, then `cwd_match` (ranked with strong fingerprint weights),
///    never falling back to `cwd.is_none()` unless `fingerprint_hits > 0`.
pub fn select_best_session_candidate<'a>(
    candidates: &'a [AgentSessionCandidate],
    agent_hint: AgentKind,
    target_cwd: Option<&str>,
    requested_session_id: Option<&str>,
    exact_pid_session_id: Option<&str>,
    screen_state: LiveScreenSessionState,
) -> Option<&'a AgentSessionCandidate> {
    if let Some(want_sid) = requested_session_id.filter(|s| !s.trim().is_empty()) {
        return candidates.iter().find(|c| c.id == want_sid);
    }

    if let Some(exact_sid) = exact_pid_session_id.filter(|s| !s.trim().is_empty()) {
        // Deterministic PID -> sessionId mapping: ONLY bind to this exact session.
        // If its transcript file does not exist yet (brand-new `claude` with zero messages),
        // return `None` instead of cross-binding to another chat!
        return candidates.iter().find(|c| c.id == exact_sid);
    }

    if screen_state == LiveScreenSessionState::FreshEmpty {
        return None;
    }

    let agent_ok = |c: &AgentSessionCandidate| {
        agent_hint == AgentKind::Unknown || c.agent == agent_hint
    };

    if screen_state == LiveScreenSessionState::StartupWithContent {
        return candidates
            .iter()
            .find(|c| agent_ok(c) && c.cwd_match && c.fingerprint_hits > 0)
            .or_else(|| {
                candidates
                    .iter()
                    .find(|c| agent_ok(c) && c.fingerprint_hits > 0)
            });
    }

    if let Some(exact) = candidates.iter().find(|c| agent_ok(c) && c.exact_match) {
        return Some(exact);
    }

    let has_target_cwd = target_cwd.is_some_and(|s| !s.trim().is_empty());
    if has_target_cwd {
        candidates
            .iter()
            .find(|c| agent_ok(c) && c.cwd_match && c.fingerprint_hits > 0)
            .or_else(|| {
                candidates
                    .iter()
                    .find(|c| agent_ok(c) && c.fingerprint_hits >= 2)
            })
            .or_else(|| candidates.iter().find(|c| agent_ok(c) && c.cwd_match))
            .or_else(|| {
                candidates
                    .iter()
                    .find(|c| agent_ok(c) && c.fingerprint_hits > 0)
            })
    } else {
        // Without a known pane CWD or deterministic PID match, NEVER blindly pick the
        // globally newest transcript from another workspace — require verified live
        // terminal screen fingerprint overlap.
        candidates
            .iter()
            .find(|c| agent_ok(c) && c.fingerprint_hits > 0)
    }
}

/// Normalize whitespace and lowercase text for live VT screen fingerprint comparison.
fn normalize_fingerprint_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut prev_ws = true;
    for ch in raw.chars() {
        if ch.is_whitespace() {
            if !prev_ws {
                out.push(' ');
                prev_ws = true;
            }
        } else {
            for lc in ch.to_lowercase() {
                out.push(lc);
            }
            prev_ws = false;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

/// Count how many live terminal screen fingerprints appear in the bound conversation snapshot's
/// recent turns (last 6 turns + title). Used for fast, pure-in-memory cross-binding detection.
pub fn snapshot_matches_screen_fingerprints(
    snap: &AgentConversationSnapshot,
    fingerprints: &[String],
) -> u32 {
    let norm_fps: Vec<String> = fingerprints
        .iter()
        .map(|fp| normalize_fingerprint_text(fp))
        .filter(|s| s.chars().count() >= 4)
        .collect();
    if norm_fps.is_empty() {
        return 0;
    }

    let mut raw_buf = String::with_capacity(4096);
    if !snap.title.trim().is_empty() {
        raw_buf.push_str(&snap.title);
        raw_buf.push('\n');
    }
    let start = snap.turns.len().saturating_sub(6);
    for turn in &snap.turns[start..] {
        if !turn.user_text.trim().is_empty() {
            raw_buf.push_str(&turn.user_text);
            raw_buf.push('\n');
        }
        if let Some(ref resp) = turn.final_response {
            if !resp.trim().is_empty() {
                raw_buf.push_str(resp);
                raw_buf.push('\n');
            }
        }
        for blk in &turn.timeline {
            match blk {
                TimelineBlock::AgentNote { text, .. } => {
                    if !text.trim().is_empty() {
                        raw_buf.push_str(text);
                        raw_buf.push('\n');
                    }
                }
                TimelineBlock::StepGroup {
                    summary,
                    tool_calls,
                    ..
                } => {
                    if !summary.trim().is_empty() {
                        raw_buf.push_str(summary);
                        raw_buf.push('\n');
                    }
                    for tc in tool_calls.iter().take(12) {
                        if !tc.title.trim().is_empty() {
                            raw_buf.push_str(&tc.title);
                            raw_buf.push('\n');
                        }
                        if !tc.input_preview.trim().is_empty() {
                            raw_buf.push_str(&tc.input_preview);
                            raw_buf.push('\n');
                        }
                        if let Some(ref out) = tc.output_preview {
                            if !out.trim().is_empty() {
                                raw_buf.push_str(out);
                                raw_buf.push('\n');
                            }
                        }
                    }
                }
            }
        }
    }

    if raw_buf.is_empty() {
        return 0;
    }
    let haystack = normalize_fingerprint_text(&raw_buf);
    norm_fps
        .iter()
        .filter(|fp| haystack.contains(fp.as_str()))
        .count() as u32
}

/// Decide whether a non-destructive verification discovery probe should switch or drop
/// an existing auto-bound session.
///
/// - Returns `None`: keep the current binding untouched (no change / false alarm).
/// - Returns `Some(None)`: drop the current binding (e.g., deterministic `exact_session_id`
///   points to a brand-new session not yet written to disk).
/// - Returns `Some(Some(cand))`: switch to `cand` (always a different session path).
pub fn pick_verified_rebind_candidate<'a>(
    current_session_id: &str,
    current_session_path: &str,
    disc: &'a SessionDiscoveryResult,
    agent_hint: AgentKind,
    target_cwd: Option<&str>,
    screen_state: LiveScreenSessionState,
    fp_conflict: bool,
) -> Option<Option<&'a AgentSessionCandidate>> {
    if let Some(exact_sid) = disc
        .exact_session_id
        .as_deref()
        .filter(|s| !s.trim().is_empty())
    {
        if exact_sid == current_session_id {
            return None;
        }
        let picked = select_best_session_candidate(
            &disc.candidates,
            agent_hint,
            target_cwd,
            None,
            Some(exact_sid),
            screen_state,
        );
        if picked.is_some_and(|c| c.path == current_session_path) {
            return None;
        }
        return Some(picked);
    }

    if fp_conflict {
        let picked = select_best_session_candidate(
            &disc.candidates,
            agent_hint,
            target_cwd,
            None,
            None,
            screen_state,
        );
        if let Some(cand) = picked {
            let strongly_proven = cand.exact_match
                || cand.fingerprint_hits >= 2
                || (cand.cwd_match && cand.fingerprint_hits > 0);
            if strongly_proven && cand.path != current_session_path {
                return Some(Some(cand));
            }
        }
    }

    None
}

/// Extract distinctive text fingerprints from a live terminal screen (`RenderedFrame::plain_text`)
/// so host-side session discovery matches the EXACT transcript running in this pane—even when
/// multiple Claude Code, Codex, or Antigravity sessions are open in the same directory.
pub fn extract_screen_fingerprints(plain_text: &str) -> Vec<String> {
    let lines: Vec<&str> = plain_text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let analysis = analyze_live_agent_screen(&lines, AgentKind::Unknown);
    if analysis.state == LiveScreenSessionState::FreshEmpty {
        return Vec::new();
    }

    let slice_start = analysis.banner_end.unwrap_or(0).min(analysis.composer_start);
    let scan_lines = &lines[slice_start..analysis.composer_start];

    let mut cleaned_lines: Vec<String> = Vec::new();
    for &raw in scan_lines {
        let raw_low = raw.to_ascii_lowercase();
        if is_clear_command_or_output(raw, &raw_low) {
            continue;
        }
        // When a startup banner is still visible, also capture short post-banner user prompts
        // (`❯ hello` / `❯ fix bug`) down to 4 chars so the first turn matches immediately.
        if analysis.state == LiveScreenSessionState::StartupWithContent {
            if let Some(rest) = strip_prompt_prefix(raw) {
                let prompt = rest.split_whitespace().collect::<Vec<_>>().join(" ");
                if !prompt.is_empty()
                    && !is_prompt_placeholder(&prompt)
                    && !prompt.starts_with('/')
                    && prompt.chars().count() >= 4
                    && !cleaned_lines.contains(&prompt)
                {
                    cleaned_lines.push(prompt);
                    continue;
                }
            }
        }
        let stripped: String = raw
            .chars()
            .map(|c| if is_tui_chrome_char(c) { ' ' } else { c })
            .collect();
        let collapsed = stripped
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        if collapsed.is_empty() {
            continue;
        }
        let has_cjk = collapsed.chars().any(is_cjk_char);
        let char_len = collapsed.chars().count();
        if (has_cjk && char_len < 6) || (!has_cjk && char_len < 16) {
            continue;
        }
        let low = collapsed.to_ascii_lowercase();
        if is_generic_tui_boilerplate(&low) {
            continue;
        }
        // Keep concise lines intact; for very long wrapped lines (> 64 chars), pick an interior
        // window aligned to whitespace so we don't chop identifiers or break on wrapped edges.
        let fp = if char_len > 64 {
            let chars: Vec<char> = collapsed.chars().collect();
            let mut start = (chars.len().saturating_sub(44)) / 2;
            while start > 0 && !chars[start - 1].is_whitespace() && start < chars.len() / 2 + 8 {
                start += 1;
            }
            let end = (start + 44).min(chars.len());
            chars[start..end].iter().collect::<String>().trim().to_string()
        } else {
            collapsed
        };
        if fp.chars().count() >= 4 && !cleaned_lines.contains(&fp) {
            cleaned_lines.push(fp);
        }
    }

    // Prioritize lines near the bottom (most recent conversation turns) plus the top 2 lines (header).
    let mut out: Vec<String> = Vec::new();
    for line in cleaned_lines.iter().rev().take(10) {
        if !out.contains(line) {
            out.push(line.clone());
        }
    }
    for line in cleaned_lines.iter().take(2) {
        if out.len() >= 12 {
            break;
        }
        if !out.contains(line) {
            out.push(line.clone());
        }
    }
    out
}

/// Extract the last `max_lines` meaningful live terminal lines (stripping box borders &
/// empty padding) so the Chat UI can show real-time build output, streaming lines, or
/// pending permission prompts directly from the pane's in-memory `libghostty-vt` buffer.
pub fn extract_live_activity_lines(plain_text: &str, max_lines: usize) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for raw in plain_text.lines() {
        let stripped: String = raw
            .chars()
            .map(|c| if matches!(c, '\u{2500}'..='\u{257F}' | '\u{2580}'..='\u{259F}') { ' ' } else { c })
            .collect();
        let trimmed = stripped.trim();
        if trimmed.is_empty() {
            continue;
        }
        let low = trimmed.to_ascii_lowercase();
        if is_generic_tui_boilerplate(&low) {
            continue;
        }
        // Skip pure punctuation / divider lines
        if trimmed.chars().all(|c| !c.is_alphanumeric() && !is_cjk_char(c)) {
            continue;
        }
        lines.push(trimmed.to_string());
    }
    let start = lines.len().saturating_sub(max_lines.max(1));
    lines[start..].to_vec()
}

fn is_cjk_char(c: char) -> bool {
    matches!(
        c as u32,
        0x3040..=0x30FF | 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xAC00..=0xD7AF | 0xF900..=0xFAFF
    )
}

fn is_tui_chrome_char(c: char) -> bool {
    matches!(
        c,
        '\u{2500}'..='\u{257F}' // Box Drawing
            | '\u{2580}'..='\u{259F}' // Block Elements
            | '\u{2800}'..='\u{28FF}' // Braille spinners
            | '▪' | '▫' | '●' | '○' | '•' | '▸' | '▹' | '▶' | '▷' | '❯' | '›' | '»' | '✳' | '✻' | '✽' | '✢' | '·'
    )
}

fn is_generic_tui_boilerplate(low: &str) -> bool {
    const NOISE: &[&str] = &[
        "esc to interrupt",
        "esc to cancel",
        "press enter",
        "shift+tab",
        "? for shortcuts",
        "bypass permissions",
        "accept edits",
        "context left",
        "tokens used",
        "ctrl+c to exit",
        "type a message",
        "send a message",
        "enter to send",
        "auto-compact",
        "tips for getting started",
        "recent activity",
        "no recent activity",
        "/resume for more",
        "run /init to create",
        "welcome back",
        "claude code v",
        "to get started, describe a task",
        "do you trust the files in this folder",
        "what's new",
        "ask codex to do anything",
        "ask anything, / for commands",
        "ctrl+p commands",
        "tab agents",
        "/help for commands",
        "pi can explain its own features",
        "show full startup help",
        "welcome to hermes",
    ];
    NOISE.iter().any(|n| low.contains(n))
}

/// Built-in slash commands shown in the Chat composer autocomplete menu for each agent.
pub fn slash_commands_for_agent(agent: AgentKind) -> Vec<SlashCommandSpec> {
    use SlashCommandKind::{Exit, Interactive, Prompt, SessionReset};
    const CLAUDE: &[SlashCommandSpec] = &[
        SlashCommandSpec { command: "/compact", description: "Compact conversation context", kind: Interactive, args_hint: Some("[instructions]") },
        SlashCommandSpec { command: "/model", description: "Switch active model", kind: Interactive, args_hint: None },
        SlashCommandSpec { command: "/clear", description: "Clear conversation & start fresh", kind: SessionReset, args_hint: None },
        SlashCommandSpec { command: "/resume", description: "Resume a previous session", kind: Interactive, args_hint: None },
        SlashCommandSpec { command: "/context", description: "Inspect context window usage", kind: Interactive, args_hint: None },
        SlashCommandSpec { command: "/cost", description: "Show token & cost usage", kind: Interactive, args_hint: None },
        SlashCommandSpec { command: "/usage", description: "Show subscription quota & limits", kind: Interactive, args_hint: None },
        SlashCommandSpec { command: "/status", description: "Show session & account status", kind: Interactive, args_hint: None },
        SlashCommandSpec { command: "/plan", description: "Enter planning mode", kind: Prompt, args_hint: Some("[task]") },
        SlashCommandSpec { command: "/review", description: "Review code changes", kind: Prompt, args_hint: None },
        SlashCommandSpec { command: "/permissions", description: "Manage tool permissions", kind: Interactive, args_hint: None },
        SlashCommandSpec { command: "/mcp", description: "Inspect & manage MCP servers", kind: Interactive, args_hint: None },
        SlashCommandSpec { command: "/memory", description: "Edit CLAUDE.md memory files", kind: Interactive, args_hint: None },
        SlashCommandSpec { command: "/agents", description: "Manage custom subagents", kind: Interactive, args_hint: None },
        SlashCommandSpec { command: "/effort", description: "Adjust reasoning effort level", kind: Interactive, args_hint: None },
        SlashCommandSpec { command: "/fast", description: "Toggle fast output mode", kind: Interactive, args_hint: None },
        SlashCommandSpec { command: "/config", description: "Open Claude Code settings", kind: Interactive, args_hint: None },
        SlashCommandSpec { command: "/init", description: "Initialize project CLAUDE.md", kind: Prompt, args_hint: None },
        SlashCommandSpec { command: "/help", description: "Show available commands", kind: Interactive, args_hint: None },
        SlashCommandSpec { command: "/exit", description: "Exit agent & return to terminal", kind: Exit, args_hint: None },
    ];
    const CODEX: &[SlashCommandSpec] = &[
        SlashCommandSpec { command: "/model", description: "Choose model & reasoning effort", kind: Interactive, args_hint: None },
        SlashCommandSpec { command: "/status", description: "Show session, context & rate limits", kind: Interactive, args_hint: None },
        SlashCommandSpec { command: "/compact", description: "Summarize conversation context", kind: Interactive, args_hint: None },
        SlashCommandSpec { command: "/new", description: "Start a new conversation", kind: SessionReset, args_hint: None },
        SlashCommandSpec { command: "/resume", description: "Resume a previous session", kind: Interactive, args_hint: None },
        SlashCommandSpec { command: "/review", description: "Review working tree or commit", kind: Prompt, args_hint: None },
        SlashCommandSpec { command: "/plan", description: "Plan before implementing", kind: Prompt, args_hint: Some("[task]") },
        SlashCommandSpec { command: "/approvals", description: "Change approval policy", kind: Interactive, args_hint: None },
        SlashCommandSpec { command: "/permissions", description: "Configure sandbox & approvals", kind: Interactive, args_hint: None },
        SlashCommandSpec { command: "/diff", description: "Show git diff inline", kind: Interactive, args_hint: None },
        SlashCommandSpec { command: "/mcp", description: "List configured MCP tools", kind: Interactive, args_hint: None },
        SlashCommandSpec { command: "/init", description: "Create AGENTS.md for this repo", kind: Prompt, args_hint: None },
        SlashCommandSpec { command: "/help", description: "Show Codex slash commands", kind: Interactive, args_hint: None },
        SlashCommandSpec { command: "/exit", description: "Exit agent & return to terminal", kind: Exit, args_hint: None },
    ];
    const AGY: &[SlashCommandSpec] = &[
        SlashCommandSpec { command: "/compact", description: "Compact & summarize context", kind: Interactive, args_hint: None },
        SlashCommandSpec { command: "/model", description: "Switch active model", kind: Interactive, args_hint: None },
        SlashCommandSpec { command: "/plan", description: "Plan step-by-step before coding", kind: Prompt, args_hint: Some("[task]") },
        SlashCommandSpec { command: "/grill-me", description: "Interactive design interview", kind: Prompt, args_hint: None },
        SlashCommandSpec { command: "/goal", description: "Long-running autonomous goal", kind: Prompt, args_hint: Some("[goal]") },
        SlashCommandSpec { command: "/boost", description: "Deep multi-perspective work", kind: Prompt, args_hint: Some("[task]") },
        SlashCommandSpec { command: "/teamwork", description: "Coordinate autonomous agents", kind: Prompt, args_hint: None },
        SlashCommandSpec { command: "/learn", description: "Persist workflow or rule", kind: Prompt, args_hint: None },
        SlashCommandSpec { command: "/schedule", description: "Schedule timer or cron job", kind: Prompt, args_hint: None },
        SlashCommandSpec { command: "/browser", description: "Web browsing & interaction", kind: Prompt, args_hint: None },
        SlashCommandSpec { command: "/clear", description: "Clear conversation & start fresh", kind: SessionReset, args_hint: None },
        SlashCommandSpec { command: "/new", description: "Start a new conversation", kind: SessionReset, args_hint: None },
        SlashCommandSpec { command: "/usage", description: "Show account quota (5h / 7d)", kind: Interactive, args_hint: None },
        SlashCommandSpec { command: "/credits", description: "Show AI credits balance", kind: Interactive, args_hint: None },
        SlashCommandSpec { command: "/help", description: "Show available commands", kind: Interactive, args_hint: None },
        SlashCommandSpec { command: "/exit", description: "Exit agent & return to terminal", kind: Exit, args_hint: None },
    ];
    const OMP: &[SlashCommandSpec] = &[
        SlashCommandSpec { command: "/model", description: "Switch active model", kind: Interactive, args_hint: Some("[model]") },
        SlashCommandSpec { command: "/compact", description: "Compact conversation context", kind: Interactive, args_hint: Some("[instructions]") },
        SlashCommandSpec { command: "/tree", description: "Browse & switch session branches", kind: Interactive, args_hint: None },
        SlashCommandSpec { command: "/fork", description: "Fork session from an earlier message", kind: Interactive, args_hint: None },
        SlashCommandSpec { command: "/new", description: "Start a new conversation", kind: SessionReset, args_hint: None },
        SlashCommandSpec { command: "/resume", description: "Resume a previous session", kind: Interactive, args_hint: None },
        SlashCommandSpec { command: "/plan", description: "Enter planning mode", kind: Prompt, args_hint: Some("[task]") },
        SlashCommandSpec { command: "/thinking", description: "Adjust reasoning thinking level", kind: Interactive, args_hint: None },
        SlashCommandSpec { command: "/session", description: "Show session info & token usage", kind: Interactive, args_hint: None },
        SlashCommandSpec { command: "/settings", description: "Open OMP settings", kind: Interactive, args_hint: None },
        SlashCommandSpec { command: "/mcp", description: "Inspect & manage MCP servers", kind: Interactive, args_hint: None },
        SlashCommandSpec { command: "/export", description: "Export session transcript", kind: Interactive, args_hint: None },
        SlashCommandSpec { command: "/reload", description: "Reload extensions, skills & config", kind: Interactive, args_hint: None },
        SlashCommandSpec { command: "/hotkeys", description: "Show keyboard shortcuts", kind: Interactive, args_hint: None },
        SlashCommandSpec { command: "/quit", description: "Exit OMP & return to terminal", kind: Exit, args_hint: None },
    ];
    const PI: &[SlashCommandSpec] = &[
        SlashCommandSpec { command: "/model", description: "Switch active model", kind: Interactive, args_hint: Some("[provider/model]") },
        SlashCommandSpec { command: "/compact", description: "Compact conversation context", kind: Interactive, args_hint: Some("[instructions]") },
        SlashCommandSpec { command: "/tree", description: "Browse & switch session tree nodes", kind: Interactive, args_hint: None },
        SlashCommandSpec { command: "/fork", description: "Fork session from an earlier message", kind: Interactive, args_hint: None },
        SlashCommandSpec { command: "/new", description: "Start a fresh session", kind: SessionReset, args_hint: None },
        SlashCommandSpec { command: "/resume", description: "Resume a saved session", kind: Interactive, args_hint: None },
        SlashCommandSpec { command: "/session", description: "Show session stats & path", kind: Interactive, args_hint: None },
        SlashCommandSpec { command: "/settings", description: "Configure Pi settings", kind: Interactive, args_hint: None },
        SlashCommandSpec { command: "/name", description: "Set a display name for this session", kind: Interactive, args_hint: Some("<name>") },
        SlashCommandSpec { command: "/export", description: "Export session to HTML", kind: Interactive, args_hint: None },
        SlashCommandSpec { command: "/reload", description: "Reload extensions, skills & themes", kind: Interactive, args_hint: None },
        SlashCommandSpec { command: "/hotkeys", description: "Show keyboard shortcuts", kind: Interactive, args_hint: None },
        SlashCommandSpec { command: "/quit", description: "Exit Pi & return to terminal", kind: Exit, args_hint: None },
    ];
    const OPENCODE: &[SlashCommandSpec] = &[
        SlashCommandSpec { command: "/models", description: "Switch active model & variant", kind: Interactive, args_hint: None },
        SlashCommandSpec { command: "/sessions", description: "Browse & switch sessions", kind: Interactive, args_hint: None },
        SlashCommandSpec { command: "/new", description: "Start a new session", kind: SessionReset, args_hint: None },
        SlashCommandSpec { command: "/compact", description: "Compact & summarize context", kind: Interactive, args_hint: None },
        SlashCommandSpec { command: "/undo", description: "Undo last turn & file edits", kind: Interactive, args_hint: None },
        SlashCommandSpec { command: "/redo", description: "Redo last undone turn", kind: Interactive, args_hint: None },
        SlashCommandSpec { command: "/thinking", description: "Toggle reasoning display", kind: Interactive, args_hint: None },
        SlashCommandSpec { command: "/share", description: "Share session link", kind: Interactive, args_hint: None },
        SlashCommandSpec { command: "/export", description: "Export session transcript", kind: Interactive, args_hint: None },
        SlashCommandSpec { command: "/help", description: "Show OpenCode commands", kind: Interactive, args_hint: None },
        SlashCommandSpec { command: "/exit", description: "Exit OpenCode & return to terminal", kind: Exit, args_hint: None },
    ];
    const HERMES: &[SlashCommandSpec] = &[
        SlashCommandSpec { command: "/model", description: "Switch active model", kind: Interactive, args_hint: Some("[model]") },
        SlashCommandSpec { command: "/reasoning", description: "Adjust reasoning effort or display", kind: Interactive, args_hint: Some("[level|show|hide]") },
        SlashCommandSpec { command: "/sessions", description: "Browse & resume previous sessions", kind: Interactive, args_hint: None },
        SlashCommandSpec { command: "/resume", description: "Resume a named session", kind: Interactive, args_hint: Some("[name]") },
        SlashCommandSpec { command: "/new", description: "Start a fresh session", kind: SessionReset, args_hint: Some("[name]") },
        SlashCommandSpec { command: "/clear", description: "Clear screen & start new session", kind: SessionReset, args_hint: None },
        SlashCommandSpec { command: "/compress", description: "Compress conversation context", kind: Interactive, args_hint: Some("[here [N]]") },
        SlashCommandSpec { command: "/undo", description: "Back up user turns & re-prompt", kind: Interactive, args_hint: Some("[N]") },
        SlashCommandSpec { command: "/retry", description: "Retry the last message", kind: Interactive, args_hint: None },
        SlashCommandSpec { command: "/branch", description: "Branch the current session", kind: Interactive, args_hint: Some("[name]") },
        SlashCommandSpec { command: "/status", description: "Show session, model & token info", kind: Interactive, args_hint: None },
        SlashCommandSpec { command: "/context", description: "Show context window breakdown", kind: Interactive, args_hint: Some("[all]") },
        SlashCommandSpec { command: "/usage", description: "Show token usage & rate limits", kind: Interactive, args_hint: None },
        SlashCommandSpec { command: "/diff", description: "Show git changes in workspace", kind: Interactive, args_hint: Some("[staged|all|session]") },
        SlashCommandSpec { command: "/approvals", description: "Set command approval mode", kind: Interactive, args_hint: Some("[manual|smart|off]") },
        SlashCommandSpec { command: "/yolo", description: "Toggle YOLO approval mode", kind: Interactive, args_hint: None },
        SlashCommandSpec { command: "/fast", description: "Toggle fast processing mode", kind: Interactive, args_hint: Some("[on|off]") },
        SlashCommandSpec { command: "/skills", description: "Browse & manage Hermes skills", kind: Interactive, args_hint: Some("[subcommand]") },
        SlashCommandSpec { command: "/tools", description: "List or toggle enabled tools", kind: Interactive, args_hint: Some("[list|enable|disable]") },
        SlashCommandSpec { command: "/memory", description: "Review pending memory writes", kind: Interactive, args_hint: Some("[pending|approve]") },
        SlashCommandSpec { command: "/stop", description: "Stop running background processes", kind: Interactive, args_hint: None },
        SlashCommandSpec { command: "/help", description: "Show Hermes commands", kind: Interactive, args_hint: None },
        SlashCommandSpec { command: "/quit", description: "Exit Hermes & return to terminal", kind: Exit, args_hint: None },
    ];
    match agent {
        AgentKind::Claude => CLAUDE.to_vec(),
        AgentKind::Codex => CODEX.to_vec(),
        AgentKind::Agy => AGY.to_vec(),
        AgentKind::Omp => OMP.to_vec(),
        AgentKind::Pi => PI.to_vec(),
        AgentKind::OpenCode => OPENCODE.to_vec(),
        AgentKind::Hermes => HERMES.to_vec(),
        AgentKind::Unknown => CLAUDE.to_vec(),
    }
}

/// Classify a user prompt that begins with `/` into `Interactive`, `SessionReset`, or `Prompt`.
/// Returns `None` if `text` is not a slash command.
pub fn classify_slash_command(text: &str) -> Option<SlashCommandKind> {
    let trimmed = text.trim();
    if !trimmed.starts_with('/') || trimmed.len() < 2 {
        return None;
    }
    let first_tok = trimmed
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    if !first_tok
        .chars()
        .skip(1)
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | ':'))
    {
        return None;
    }
    match first_tok.as_str() {
        "/exit" | "/quit" => Some(SlashCommandKind::Exit),
        "/clear" | "/new" | "/reset" => Some(SlashCommandKind::SessionReset),
        "/model" | "/models" | "/resume" | "/permissions" | "/approvals" | "/mcp" | "/config"
        | "/settings" | "/theme" | "/status" | "/cost" | "/context" | "/usage" | "/credits"
        | "/diff" | "/compact" | "/help" | "/memory" | "/agents" | "/hooks" | "/fast"
        | "/effort" | "/login" | "/logout" | "/doctor" | "/stats" | "/vim" | "/export"
        | "/bug" | "/feedback" | "/sandbox" | "/mention" | "/statusline" | "/tree" | "/fork"
        | "/session" | "/thinking" | "/reload" | "/hotkeys" | "/name" | "/copy" | "/share"
        | "/sessions" | "/undo" | "/redo" | "/summarize" | "/reasoning" | "/compress" | "/yolo"
        | "/skills" | "/tools" | "/personality" | "/insights" | "/stop" | "/branch"
        | "/rollback" | "/retry" | "/title" | "/cron" | "/plugins" | "/version" => {
            Some(SlashCommandKind::Interactive)
        }
        _ => Some(SlashCommandKind::Prompt),
    }
}

/// Extract the bottom `max_lines` of the live VT terminal screen preserving alignment,
/// box drawing, and selection cursors (`❯`, `>`, `●`) for the inline interactive VT panel.
pub fn extract_vt_screen_lines(plain_text: &str, max_lines: usize) -> Vec<String> {
    let mut rows: Vec<String> = plain_text
        .lines()
        .map(|l| l.trim_end().to_string())
        .collect();
    while rows.last().is_some_and(|l| l.is_empty()) {
        rows.pop();
    }
    let first_non_empty = rows.iter().position(|l| !l.is_empty()).unwrap_or(rows.len());
    let trimmed = &rows[first_non_empty..];
    let limit = max_lines.max(1);
    let start = trimmed.len().saturating_sub(limit);
    trimmed[start..].to_vec()
}

/// Infer standard model context window size in tokens when not explicitly reported in JSONL.
pub fn default_context_window_for_model(model: Option<&str>, agent: AgentKind) -> Option<u64> {
    if let Some(m) = model {
        let low = m.to_ascii_lowercase();
        if low.contains("1m") || low.contains("gemini") || low.contains("orchestrator") {
            return Some(1_000_000);
        }
        if low.contains("opus-4-6")
            || low.contains("opus-4.6")
            || low.contains("sonnet-4-6")
            || low.contains("sonnet-4.6")
            || low.contains("opus-5")
            || low.contains("sonnet-5")
        {
            return Some(1_000_000);
        }
        if low.contains("claude") || low.contains("opus") || low.contains("sonnet") || low.contains("haiku") {
            return Some(200_000);
        }
        if low.contains("gpt-5") || low.contains("codex") {
            return Some(272_000);
        }
        if low.contains("o3") || low.contains("o4") || low.contains("gpt-4") {
            return Some(200_000);
        }
    }
    match agent {
        AgentKind::Claude => Some(200_000),
        AgentKind::Codex => Some(272_000),
        AgentKind::Agy => Some(1_000_000),
        AgentKind::Omp | AgentKind::Pi | AgentKind::OpenCode | AgentKind::Hermes => Some(200_000),
        AgentKind::Unknown => None,
    }
}

/// Format a token count compactly (e.g. `12.4K`, `1.2M`).
pub fn format_compact_tokens(tokens: u64) -> String {
    if tokens >= 1_000_000 {
        format!("{:.1}M", tokens as f64 / 1_000_000.0)
    } else if tokens >= 10_000 {
        format!("{}K", (tokens + 500) / 1_000)
    } else if tokens >= 1_000 {
        format!("{:.1}K", tokens as f64 / 1_000.0)
    } else {
        tokens.to_string()
    }
}

/// Format a quota reset hint compactly for tight status bars & header pills:
/// - `"5d 19h 46m"` -> `"5d19h"` (top 2 non-zero duration units, no spaces)
/// - `"2h 24m"` -> `"2h24m"`
/// - `"0d 45m"` -> `"45m"`
/// - `"8:59pm"` / `"Dec 24"` -> kept as-is.
pub fn format_compact_reset_hint(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let toks: Vec<&str> = trimmed.split_whitespace().collect();
    if !toks.is_empty()
        && toks.iter().all(|tok| {
            let b = tok.as_bytes();
            b.len() >= 2
                && matches!(b[b.len() - 1].to_ascii_lowercase(), b'd' | b'h' | b'm')
                && b[..b.len() - 1].iter().all(|c| c.is_ascii_digit())
        })
    {
        let mut out = String::new();
        let mut kept = 0usize;
        for tok in &toks {
            let num: u64 = tok[..tok.len() - 1].parse().unwrap_or(0);
            if num == 0 {
                continue;
            }
            let unit = tok.as_bytes()[tok.len() - 1].to_ascii_lowercase() as char;
            out.push_str(&format!("{num}{unit}"));
            kept += 1;
            if kept >= 2 {
                break;
            }
        }
        if !out.is_empty() {
            return out;
        }
    }
    trimmed.to_string()
}

/// Scrape context percentage, cost, subscription plan badge, and rate-limit / quota windows
/// (both single-line status bars like `5h 38% · 7d 62%` and multi-line `/usage` / `/status`
/// TUI dialogs like Claude Code's `Current session` / `Current week` or Antigravity's `/usage`
/// overlay) from a live `libghostty-vt` screen.
pub fn extract_vt_usage_and_limits(plain_text: &str, agent: AgentKind) -> AgentUsageSummary {
    extract_vt_usage_and_limits_for_model(plain_text, agent, None)
}

/// Return true when an Antigravity (`agy`) active model belongs to the third-party
/// Claude / GPT / OpenAI quota pool rather than the Gemini / Orchestrator pool.
pub fn is_agy_third_party_model(model: Option<&str>) -> bool {
    model.is_some_and(|m| {
        let low = m.to_ascii_lowercase();
        if low.contains("orchestrator") {
            return false;
        }
        low.contains("claude")
            || low.contains("opus")
            || low.contains("sonnet")
            || low.contains("haiku")
            || low.contains("gpt")
            || low.contains("codex")
            || low.contains("openai")
            || low.contains("o3")
            || low.contains("o4")
    })
}

/// Bucket key separating Antigravity's Gemini vs third-party (Claude/GPT/OpenAI) quota pools
/// in `TranscriptTailCache` so panes running different model groups never overwrite each other.
pub fn agy_quota_bucket(agent: AgentKind, model: Option<&str>) -> &'static str {
    if agent == AgentKind::Agy {
        if is_agy_third_party_model(model) {
            "3p"
        } else {
            "gemini"
        }
    } else {
        ""
    }
}

/// Model-aware variant of [`extract_vt_usage_and_limits`] that selects the matching Antigravity
/// quota group (`Gemini Models` vs `Claude and GPT models`) when `active_model` is known.
pub fn extract_vt_usage_and_limits_for_model(
    plain_text: &str,
    agent: AgentKind,
    active_model: Option<&str>,
) -> AgentUsageSummary {
    let mut out = AgentUsageSummary::default();
    let non_empty: Vec<&str> = plain_text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let start = non_empty.len().saturating_sub(48);
    let full_screen = &non_empty[start..];

    // When Antigravity's `/usage` overlay (`└ Models & Quota` or `╭─ Usage`) is open, restrict
    // quota-window parsing strictly to the overlay region so chat prose above it mentioning
    // quotas/percentages can never pollute the scraped numbers. Still inspect the banner above
    // it for `plan_label` (e.g. `(Google AI Ultra)`).
    let agy_overlay_start = if agent == AgentKind::Agy {
        full_screen.iter().rposition(|l| {
            let low = l.to_ascii_lowercase();
            (l.starts_with('└') && low.contains("models & quota"))
                || ((l.starts_with('╭') || l.starts_with('┌')) && low.contains("usage"))
        })
    } else {
        None
    };
    if let Some(ov_idx) = agy_overlay_start {
        for raw_line in &full_screen[..ov_idx] {
            let low = raw_line.to_ascii_lowercase();
            if out.plan_label.is_none()
                && (low.contains("google ai") || low.contains("antigravity") || low.contains("plan"))
            {
                for (needle, label) in [
                    ("google ai ultra", "Ultra"),
                    ("ai ultra", "Ultra"),
                    ("ai pro", "Pro"),
                    ("team", "Team"),
                ] {
                    if low.contains(needle) {
                        out.plan_label = Some(label.to_string());
                        break;
                    }
                }
            }
        }
    }
    let screen = match agy_overlay_start {
        Some(ov_idx) => &full_screen[ov_idx..],
        None => full_screen,
    };

    let wants_third_party = is_agy_third_party_model(active_model);
    // Antigravity (`agy`) only displays 5h / 7d quotas inside its `/usage` overlay or `agy usage`
    // table; never scrape accidental `%` / `7d` prose from normal conversation scrollback.
    let has_agy_quota_table = full_screen.iter().any(|l| {
        let low = l.to_ascii_lowercase();
        low == "quota:"
            || low.contains("weekly limit remaining")
            || low.contains("five hour limit remaining")
            || low.contains("5-hour limit remaining")
    });
    let allow_quota_scrape =
        agent != AgentKind::Agy || agy_overlay_start.is_some() || has_agy_quota_table;

    // (label, header_implied_remaining)
    let mut pending_section: Option<(&'static str, bool)> = None;
    let mut last_recorded: Option<&'static str> = None;
    let mut pending_reset_label: Option<&'static str> = None;
    // Track current Antigravity model-group section (`"gemini"`, `"3p"`, or `"other"` footer).
    let mut agy_group: Option<&'static str> = None;

    let upsert_quota = |windows: &mut Vec<QuotaWindow>,
                        lbl: &'static str,
                        used: u8,
                        reset_hint: Option<String>| {
        if let Some(existing) = windows.iter_mut().find(|w| w.label == lbl) {
            existing.used_percent = used;
            if reset_hint.is_some() {
                existing.reset_hint = reset_hint;
            }
        } else {
            windows.push(QuotaWindow {
                label: lbl.to_string(),
                used_percent: used,
                reset_hint,
            });
        }
    };

    for raw_line in screen {
        let line = raw_line
            .trim_matches(|c: char| matches!(c, '│' | '┃' | '║' | '┌' | '┐' | '└' | '┘' | '╭' | '╮' | '╰' | '╯' | '─' | '═'))
            .trim();
        if line.is_empty() {
            continue;
        }
        let low = line.to_ascii_lowercase();

        if agent == AgentKind::Agy {
            let next_group = if low.contains("claude and gpt")
                || low.contains("claude & gpt")
                || low.contains("claude models")
                || low.contains("openai models")
                || low.contains("gpt models")
                || low.contains("third-party")
                || low.contains("3rd party")
            {
                Some("3p")
            } else if low.contains("gemini models")
                || low.starts_with("gemini ")
                || low == "gemini"
            {
                Some("gemini")
            } else if low.starts_with("plan ")
                || low == "plan"
                || low.contains("model credits")
                || low.contains("extra usage")
                || low.contains("within each group")
            {
                Some("other")
            } else {
                None
            };
            if let Some(grp) = next_group {
                if agy_group != Some(grp) {
                    agy_group = Some(grp);
                    pending_section = None;
                    last_recorded = None;
                    pending_reset_label = None;
                }
            }
        }

        // 1. Detect cost like "$1.24" in status/usage lines
        if out.cost_label.is_none() {
            if let Some(cost) = find_dollar_amount(line) {
                out.cost_label = Some(cost);
            }
        }

        // 2. Detect subscription plan badge when paired with agent/account/limit hints
        if out.plan_label.is_none() {
            let looks_like_sub_line = low.contains("claude")
                || low.contains("codex")
                || low.contains("antigravity")
                || low.contains("gemini")
                || low.contains("google ai")
                || low.contains("limit")
                || low.contains("quota")
                || low.contains("plan")
                || low.contains("usage")
                || low.contains("5h")
                || low.contains("7d")
                || low.contains("weekly")
                || low.contains("·")
                || low.contains("|");
            if looks_like_sub_line {
                for (needle, label) in [
                    ("max 20x", "Max 20x"),
                    ("max 5x", "Max 5x"),
                    ("claude max", "Max"),
                    ("claude pro", "Pro"),
                    ("chatgpt pro", "Pro"),
                    ("chatgpt plus", "Plus"),
                    ("codex pro", "Pro"),
                    ("codex plus", "Plus"),
                    ("google ai ultra", "Ultra"),
                    ("ai ultra", "Ultra"),
                    ("ai pro", "Pro"),
                    ("team", "Team"),
                ] {
                    if low.contains(needle) {
                        out.plan_label = Some(label.to_string());
                        break;
                    }
                }
            }
        }

        let is_agy_preferred_group = agent != AgentKind::Agy
            || match agy_group {
                Some("3p") => wants_third_party,
                Some("gemini") => !wants_third_party,
                Some(_) => false,
                None => !(wants_third_party && agy_overlay_start.is_some()),
            };
        // Strict isolation: inside Antigravity `/usage`, never parse quota rows, headers,
        // or reset lines from another model group (e.g. Claude/GPT when on Gemini, or vice versa)
        // or from footer prose/plan sections.
        if agent == AgentKind::Agy && !is_agy_preferred_group {
            continue;
        }

        // 3. Detect multi-line `/usage` / `/status` section headers (e.g. Claude Code's
        //    `Current session` / `Current week (all models)` or Antigravity's
        //    `Five Hour Limit Remaining` / `Weekly Limit Remaining`).
        if allow_quota_scrape {
            let clean_reset_line = line
                .trim_start_matches(|c: char| matches!(c, '•' | '·' | '-' | '*' | ' '))
                .trim();
            let clean_reset_low = clean_reset_line.to_ascii_lowercase();
            let header_remaining = low.contains("remaining") || low.contains("left");
            if let Some(lbl) = pending_reset_label.take() {
                if clean_reset_low.starts_with("in ") || clean_reset_low.starts_with("on ") {
                    if let Some(hint) =
                        extract_reset_line_hint(&format!("Refreshes {clean_reset_line}"))
                    {
                        if let Some(existing) = out.quota_windows.iter_mut().find(|w| w.label == lbl)
                        {
                            if existing.reset_hint.is_none() {
                                existing.reset_hint = Some(hint);
                            }
                        }
                        continue;
                    }
                }
            }
            if (low.contains("current session")
                || low.contains("session usage")
                || low.contains("5-hour")
                || low.contains("5 hour")
                || low.contains("five hour")
                || (low.contains("5h") && !low.contains('%')))
                && !low.contains('%')
            {
                pending_section = Some(("5h", header_remaining));
            } else if (low.contains("current week")
                || low.contains("weekly usage")
                || low.contains("weekly limit")
                || low.contains("7-day")
                || (low.contains("7d") && !low.contains('%')))
                && !low.contains('%')
                && !(out.quota_windows.iter().any(|w| w.label == "7d")
                    && (low.contains("sonnet only") || low.contains("opus only")))
            {
                pending_section = Some(("7d", header_remaining));
            } else if low.contains("sonnet only")
                || low.contains("opus only")
                || low.contains("extra usage")
            {
                // Do not overwrite the primary 7d bar with secondary per-model / extra-usage sub-bars
                pending_section = None;
            } else if clean_reset_low.starts_with("resets")
                || clean_reset_low.starts_with("refreshes")
            {
                if let Some(lbl) = last_recorded {
                    if let Some(hint) = extract_reset_line_hint(clean_reset_line) {
                        if let Some(existing) = out.quota_windows.iter_mut().find(|w| w.label == lbl)
                        {
                            if existing.reset_hint.is_none() {
                                existing.reset_hint = Some(hint);
                            }
                        }
                    } else if clean_reset_low.trim_end_matches(':') == "refreshes"
                        || clean_reset_low.trim_end_matches(':') == "resets"
                    {
                        pending_reset_label = Some(lbl);
                    }
                }
                continue;
            }
        }

        // 4. Split line by common status-bar separators (`·`, `|`, `•`, `│`) for targeted parsing
        let mut matched_on_line = false;
        for seg in line.split(['·', '|', '•', '│']) {
            let seg_trim = seg.trim();
            if seg_trim.is_empty() {
                continue;
            }
            let seg_low = seg_trim.to_ascii_lowercase();
            let Some(pct) = find_percent_value(&seg_low) else {
                continue;
            };
            let is_remaining = seg_low.contains("left") || seg_low.contains("remaining");
            let used = if is_remaining {
                100u8.saturating_sub(pct)
            } else {
                pct
            };
            let reset_hint = extract_inline_reset_hint(seg_trim)
                .or_else(|| extract_paren_hint(seg_trim));

            // Context window usage
            if seg_low.contains("ctx") || seg_low.contains("context") {
                out.context_percent = Some(used);
                matched_on_line = true;
                continue;
            }

            if !allow_quota_scrape {
                continue;
            }

            // Subscription quota windows: 5h / session / 7d / weekly / daily / quota / limit
            let qlabel = if seg_low.contains("5h")
                || seg_low.contains("5-hour")
                || seg_low.contains("5 hour")
                || seg_low.contains("five hour")
                || seg_low.contains("5 hr")
                || seg_low.contains("current session")
            {
                Some("5h")
            } else if seg_low.contains("7d")
                || seg_low.contains("7-day")
                || seg_low.contains("weekly")
                || seg_low.contains("current week")
                || seg_low.contains("week")
            {
                Some("7d")
            } else if seg_low.contains("24h") || seg_low.contains("daily") {
                Some("24h")
            } else if seg_low.contains("session")
                && (seg_low.contains("limit")
                    || seg_low.contains("quota")
                    || seg_low.contains("used")
                    || is_remaining)
            {
                Some("5h")
            } else if seg_low.contains("quota") || seg_low.contains("limit") {
                Some("Quota")
            } else {
                None
            };

            if let Some(lbl) = qlabel {
                let no_inline_reset = reset_hint.is_none();
                upsert_quota(&mut out.quota_windows, lbl, used, reset_hint);
                last_recorded = Some(lbl);
                if no_inline_reset
                    && (seg_low.ends_with("refreshes")
                        || seg_low.ends_with("resets")
                        || seg_low.ends_with("refreshes:")
                        || seg_low.ends_with("resets:"))
                {
                    pending_reset_label = Some(lbl);
                }
                pending_section = None;
                matched_on_line = true;
            }
        }

        // 5. If a progress-bar line carried only `% used` / `% left` (or a right-edge-clipped
        //    decimal bar on narrow `agy 1.6.4+` terminals like `[████░] 98.17` / `[████░] 98.`)
        //    right under a section header, bind it to `pending_section`.
        if allow_quota_scrape && !matched_on_line {
            let effective_section = pending_section.or_else(|| {
                // When an `agy` `/usage` viewport is scrolled past `Five Hour Limit Remaining`
                // on a short terminal, its bar can appear right under `└ Models & Quota` before
                // `CLAUDE AND GPT MODELS` with `agy_group == None`.
                if agent == AgentKind::Agy
                    && !wants_third_party
                    && agy_overlay_start.is_some()
                    && agy_group.is_none()
                    && is_progress_bar_line(line)
                    && !out.quota_windows.iter().any(|w| w.label == "5h")
                {
                    Some(("5h", true))
                } else {
                    None
                }
            });
            if let Some((lbl, hdr_remaining)) = effective_section {
                if let Some(pct) =
                    find_percent_value(&low).or_else(|| find_bar_clipped_percent_value(line))
                {
                    let is_remaining =
                        low.contains("left") || low.contains("remaining") || hdr_remaining;
                    let used = if is_remaining {
                        100u8.saturating_sub(pct)
                    } else {
                        pct
                    };
                    let reset_hint = extract_inline_reset_hint(line)
                        .or_else(|| extract_paren_hint(line));
                    let no_inline_reset = reset_hint.is_none();
                    upsert_quota(&mut out.quota_windows, lbl, used, reset_hint);
                    last_recorded = Some(lbl);
                    if no_inline_reset
                        && (low.ends_with("refreshes")
                            || low.ends_with("resets")
                            || low.ends_with("refreshes:")
                            || low.ends_with("resets:"))
                    {
                        pending_reset_label = Some(lbl);
                    }
                    pending_section = None;
                }
            }
        }
    }

    // Keep consistent `5h` before `7d` ordering in the UI.
    out.quota_windows.sort_by_key(|w| match w.label.as_str() {
        "5h" => 0,
        "24h" => 1,
        "7d" => 2,
        _ => 3,
    });

    if out.plan_label.is_none() && !out.quota_windows.is_empty() {
        out.plan_label = Some("Sub".to_string());
    }

    // 6. Inspect the bottom status footer lines (last 6 non-empty lines) for live model,
    //    thinking/effort level, and interaction mode (e.g. Plan / Accept Edits / Bypass).
    let footer_start = non_empty.len().saturating_sub(6);
    for raw_line in non_empty[footer_start..].iter().rev() {
        let line = raw_line
            .trim_matches(|c: char| matches!(c, '│' | '┃' | '║' | '┌' | '┐' | '└' | '┘' | '╭' | '╮' | '╰' | '╯' | '─' | '═'))
            .trim();
        if line.is_empty() {
            continue;
        }
        let low = line.to_ascii_lowercase();
        if out.mode_label.is_none() {
            if low.contains("plan mode") {
                out.mode_label = Some("Plan".to_string());
            } else if low.contains("accept edits") {
                out.mode_label = Some("Accept Edits".to_string());
            } else if low.contains("bypass permissions") {
                out.mode_label = Some("Bypass".to_string());
            }
        }
        if out.thinking_level.is_none() {
            out.thinking_level = extract_vt_footer_thinking_level(line);
        }
        if out.model.is_none() {
            out.model = extract_vt_footer_model(line);
        }
    }
    if out.thinking_level.is_none() {
        if let Some(ref m) = out.model {
            out.thinking_level = infer_thinking_level_from_model(m);
        }
    }
    out
}

/// Normalize raw thinking / reasoning effort strings across Claude, Codex, Antigravity, OMP, and Pi.
pub fn normalize_thinking_level(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "off" | "none" | "disabled" => Some("Off"),
        "minimal" | "min" => Some("Minimal"),
        "low" => Some("Low"),
        "medium" | "med" => Some("Medium"),
        "high" => Some("High"),
        "xhigh" | "x-high" | "extra high" | "extra_high" => Some("XHigh"),
        "max" | "ultrathink" => Some("Max"),
        _ => None,
    }
}

/// Extract an embedded thinking/effort suffix from a model name (e.g. `Gemini 4 Neon (High)` or `gpt-5-xhigh`).
pub fn infer_thinking_level_from_model(model: &str) -> Option<String> {
    let low = model.trim().to_ascii_lowercase();
    for (pat, norm) in [
        ("(xhigh)", "XHigh"),
        ("(extra high)", "XHigh"),
        ("(high)", "High"),
        ("(medium)", "Medium"),
        ("(low)", "Low"),
        ("(minimal)", "Minimal"),
        ("(max)", "Max"),
        ("(off)", "Off"),
    ] {
        if low.contains(pat) {
            return Some(norm.to_string());
        }
    }
    for (suffix, norm) in [
        ("-xhigh", "XHigh"),
        ("-high", "High"),
        ("-medium", "Medium"),
        ("-low", "Low"),
        ("-minimal", "Minimal"),
        (":xhigh", "XHigh"),
        (":high", "High"),
        (":medium", "Medium"),
        (":low", "Low"),
        (":minimal", "Minimal"),
        (":off", "Off"),
    ] {
        if low.ends_with(suffix) {
            return Some(norm.to_string());
        }
    }
    None
}

fn extract_vt_footer_thinking_level(line: &str) -> Option<String> {
    let low = line.to_ascii_lowercase();
    // Explicit effort/thinking cues (Claude Code `high effort`, `ultrathink`, `thinking: high`)
    for (needle, norm) in [
        ("ultrathink", "Max"),
        ("max effort", "Max"),
        ("xhigh effort", "XHigh"),
        ("high effort", "High"),
        ("medium effort", "Medium"),
        ("low effort", "Low"),
        ("effort: max", "Max"),
        ("effort: xhigh", "XHigh"),
        ("effort: high", "High"),
        ("effort: medium", "Medium"),
        ("effort: low", "Low"),
        ("thinking: xhigh", "XHigh"),
        ("thinking: high", "High"),
        ("thinking: medium", "Medium"),
        ("thinking: low", "Low"),
        ("thinking: minimal", "Minimal"),
        ("thinking: off", "Off"),
        ("thinking off", "Off"),
    ] {
        if low.contains(needle) {
            return Some(norm.to_string());
        }
    }
    // Delimited status-bar segments (e.g. Pi/OMP `claude-sonnet-4-6 • high`, Codex `gpt-5-codex · medium`,
    // Agy `esc to cancel   auto · Orchestrator · Gemini Neon · xhigh`)
    for seg_trim in split_footer_segments(line) {
        if let Some(norm) = normalize_thinking_level(seg_trim) {
            return Some(norm.to_string());
        }
        // e.g. `claude-sonnet-4-6 (high)` or `gpt-5.2-codex high`
        if let Some(inferred) = infer_thinking_level_from_model(seg_trim) {
            return Some(inferred);
        }
        let tokens: Vec<&str> = seg_trim.split_whitespace().collect();
        if tokens.len() >= 2 {
            if let Some(last) = tokens.last() {
                let cleaned = last.trim_matches(|c: char| matches!(c, '(' | ')' | '[' | ']' | ','));
                if let Some(norm) = normalize_thinking_level(cleaned) {
                    // Guard: only treat trailing level word as thinking level when paired with a model/thinking hint
                    let seg_low = seg_trim.to_ascii_lowercase();
                    if seg_low.contains("claude")
                        || seg_low.contains("gpt")
                        || seg_low.contains("gemini")
                        || seg_low.contains("orchestrator")
                        || seg_low.contains("opus")
                        || seg_low.contains("sonnet")
                        || seg_low.contains("haiku")
                        || seg_low.contains("codex")
                        || seg_low.contains("qwen")
                        || seg_low.contains("deepseek")
                        || seg_low.contains("o3")
                        || seg_low.contains("o4")
                        || seg_low.contains("think")
                        || seg_low.contains("effort")
                        || seg_low.contains("reason")
                    {
                        return Some(norm.to_string());
                    }
                }
            }
        }
    }
    None
}

/// Split a terminal footer line by status-bar delimiters (`·`, `|`, `•`, `│`) AND by runs
/// of 2+ ASCII spaces so left-aligned key hints (`? for shortcuts`, `esc to cancel`) are
/// cleanly separated from right-aligned model / mode / effort segments.
fn split_footer_segments(line: &str) -> Vec<&str> {
    let mut out = Vec::new();
    for primary in line.split(['·', '|', '•', '│']) {
        let mut rest = primary.trim();
        while !rest.is_empty() {
            if let Some(gap) = rest.find("  ") {
                let head = rest[..gap].trim();
                if !head.is_empty() {
                    out.push(head);
                }
                rest = rest[gap..].trim_start_matches(' ');
            } else {
                let tail = rest.trim();
                if !tail.is_empty() {
                    out.push(tail);
                }
                break;
            }
        }
    }
    out
}

/// Strip a bare trailing effort token (e.g. `"Gemini Neon xhigh"` -> `"Gemini Neon"`),
/// preserving parenthesized suffixes like `"(Neon)"` or `"(High)"`.
fn strip_trailing_bare_effort(s: &str) -> &str {
    let trimmed = s.trim();
    let Some((head, last)) = trimmed.rsplit_once(char::is_whitespace) else {
        return trimmed;
    };
    if !last.starts_with('(') && !last.ends_with(')') && normalize_thinking_level(last).is_some() {
        head.trim_end()
    } else {
        trimmed
    }
}

/// Extract a concise Orchestrator sub-model variant label (e.g. `"Neon"`, `"Carbon"`,
/// `"Helium"`, `"Hydrogen"`, `"Opus 4.6"`) from a model display name or ID.
pub fn extract_orchestrator_variant(raw: &str) -> Option<String> {
    let trimmed = strip_trailing_bare_effort(raw);
    let low = trimmed.to_ascii_lowercase();
    if low.is_empty() {
        return None;
    }
    // Already formatted like `Orchestrator (Neon)` -> extract inside parens.
    if let (Some(lp), Some(rp)) = (trimmed.find('('), trimmed.rfind(')')) {
        if lp < rp && low.starts_with("orchestrator") {
            let inner = trimmed[lp + 1..rp].trim();
            if !inner.is_empty() && normalize_thinking_level(inner).is_none() {
                return Some(inner.to_string());
            }
        }
    }
    for (needle, label) in [
        ("neon", "Neon"),
        ("carbon", "Carbon"),
        ("helium", "Helium"),
        ("hydrogen", "Hydrogen"),
    ] {
        if low.contains(needle) {
            return Some(label.to_string());
        }
    }
    if let Some(rest) = low.strip_prefix("claude-") {
        let parts: Vec<&str> = rest.split('-').collect();
        if parts.len() >= 3 && parts[1].chars().all(|c| c.is_ascii_digit()) {
            let fam = match parts[0] {
                "opus" => "Opus",
                "sonnet" => "Sonnet",
                "haiku" => "Haiku",
                other => other,
            };
            return Some(format!("{fam} {}.{}", parts[1], parts[2]));
        }
    }
    if let Some(rest) = trimmed
        .strip_prefix("Claude ")
        .or_else(|| trimmed.strip_prefix("claude "))
    {
        let r = rest.trim();
        if !r.is_empty() {
            return Some(r.to_string());
        }
    }
    if low.starts_with("opus ")
        || low.starts_with("sonnet ")
        || low.starts_with("haiku ")
        || low.starts_with("gpt-")
        || low.starts_with("gpt ")
    {
        return Some(trimmed.to_string());
    }
    if is_orchestrator_segment(&low) {
        return None;
    }
    if trimmed.len() <= 24 {
        return Some(trimmed.to_string());
    }
    None
}

/// Format an Orchestrator model display name with an optional sub-model variant
/// (e.g. `"Orchestrator (Neon)"`, `"Orchestrator (Carbon)"`, or `"Orchestrator"`).
pub fn format_orchestrator_model_name(sub_model: Option<&str>) -> String {
    if let Some(variant) = sub_model.and_then(extract_orchestrator_variant) {
        format!("Orchestrator ({variant})")
    } else {
        "Orchestrator".to_string()
    }
}

fn is_noisy_footer_segment(low: &str) -> bool {
    low.contains("shift+tab")
        || low.contains("esc to")
        || low.contains("ctrl+")
        || low.contains("http://")
        || low.contains("https://")
        || low.contains("error")
        || low.contains("for shortcuts")
        || low.contains("for commands")
        || low.contains("press up")
        || low.contains("models within")
        || low.contains("navigate")
        || low.contains("pgup")
        || low.contains("esc close")
        || low.contains("to dismiss")
}

fn is_orchestrator_segment(low: &str) -> bool {
    if low == "orchestrator"
        || low.starts_with("orchestrator ")
        || low.starts_with("orchestrator(")
        || low.starts_with("orchestrator-")
        || low.starts_with("orchestrator/")
    {
        return true;
    }
    if low.ends_with('…') || low.ends_with("...") {
        let stem = low.trim_end_matches('…').trim_end_matches('.');
        if stem.len() >= 6 && "orchestrator".starts_with(stem) {
            return true;
        }
    }
    false
}

fn match_non_orchestrator_model_segment(s: &str) -> Option<String> {
    let cleaned = strip_trailing_bare_effort(s);
    let low = cleaned.to_ascii_lowercase();
    if cleaned.is_empty() || cleaned.len() > 72 || is_noisy_footer_segment(&low) {
        return None;
    }
    // Friendly display names (e.g. `Gemini 4 Neon (High)`, `Claude Opus 4.6`, `GPT-5.2`)
    if (low.starts_with("gemini ")
        || low.starts_with("claude ")
        || low.starts_with("gpt-")
        || low.starts_with("gpt ")
        || low.starts_with("opus ")
        || low.starts_with("sonnet ")
        || low.starts_with("haiku ")
        || low.starts_with("deepseek ")
        || low.starts_with("qwen ")
        || low.starts_with("kimi ")
        || low.starts_with("glm ")
        || low.starts_with("minimax ")
        || low.starts_with("grok ")
        || low.starts_with("llama "))
        && cleaned.split_whitespace().count() <= 5
    {
        return Some(cleaned.to_string());
    }
    // Scan individual tokens for provider/model IDs (e.g. `(anthropic) claude-sonnet-4-6`, `openai/gpt-5.2-codex`)
    for raw_tok in cleaned.split_whitespace() {
        let tok = raw_tok.trim_matches(|c: char| matches!(c, '(' | ')' | '[' | ']' | ',' | '`'));
        let tlow = tok.to_ascii_lowercase();
        let tail = tlow.rsplit('/').next().unwrap_or(&tlow);
        let is_model_id = (tail.starts_with("claude-")
            || tail.starts_with("gpt-")
            || tail.starts_with("gemini-")
            || tail.starts_with("o1-")
            || tail.starts_with("o3-")
            || tail.starts_with("o4-")
            || tail.starts_with("qwen")
            || tail.starts_with("deepseek-")
            || tail.starts_with("kimi-")
            || tail.starts_with("glm-")
            || tail.starts_with("minimax-")
            || tail.starts_with("grok-")
            || tail.starts_with("llama-")
            || tail.starts_with("mistral-")
            || tail.starts_with("codestral-"))
            && tail.len() >= 5
            && tail.chars().any(|c| c.is_ascii_digit());
        if is_model_id {
            return Some(tok.to_string());
        }
    }
    None
}

fn extract_vt_footer_model(line: &str) -> Option<String> {
    let segs: Vec<&str> = split_footer_segments(line)
        .into_iter()
        .filter(|s| !s.is_empty() && s.len() <= 72 && !is_noisy_footer_segment(&s.to_ascii_lowercase()))
        .collect();
    if segs.is_empty() {
        return None;
    }

    // 1. Prioritize Orchestrator segments (e.g. `auto · Orchestrator · Gemini Neon · xhigh`,
    //    `Orchestrator (Neon)`, or narrow-screen truncated `auto · Orchest...`).
    if let Some((orch_idx, orch_seg)) = segs
        .iter()
        .enumerate()
        .find(|(_, s)| is_orchestrator_segment(&s.to_ascii_lowercase()))
    {
        let orch_clean = strip_trailing_bare_effort(orch_seg);
        if let Some(variant) = extract_orchestrator_variant(orch_clean) {
            return Some(format!("Orchestrator ({variant})"));
        }
        // Look for a sibling sub-model segment on the same footer line (e.g. `Gemini Neon` / `Gemini Carbon`)
        for (idx, other) in segs.iter().enumerate() {
            if idx == orch_idx {
                continue;
            }
            if let Some(sibling) = match_non_orchestrator_model_segment(other) {
                return Some(format_orchestrator_model_name(Some(&sibling)));
            }
        }
        return Some("Orchestrator".to_string());
    }

    // 2. Standard single-model footer segments
    for seg in segs {
        if let Some(m) = match_non_orchestrator_model_segment(seg) {
            return Some(m);
        }
    }
    None
}

/// Extract the live active model name from the bottom status footer lines of a `libghostty-vt` screen.
pub fn extract_vt_live_model(plain_text: &str) -> Option<String> {
    let non_empty: Vec<&str> = plain_text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let footer_start = non_empty.len().saturating_sub(6);
    for raw_line in non_empty[footer_start..].iter().rev() {
        let line = raw_line
            .trim_matches(|c: char| {
                matches!(
                    c,
                    '│' | '┃' | '║' | '┌' | '┐' | '└' | '┘' | '╭' | '╮' | '╰' | '╯' | '─' | '═'
                )
            })
            .trim();
        if line.is_empty() {
            continue;
        }
        if let Some(m) = extract_vt_footer_model(line) {
            return Some(m);
        }
    }
    None
}

/// Detect whether the live VT screen currently shows an open `/usage` or `/status` TUI modal/overlay.
pub fn looks_like_usage_overlay(plain_text: &str, agent: AgentKind) -> bool {
    let non_empty: Vec<&str> = plain_text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let tail_start = non_empty.len().saturating_sub(48);
    let tail = &non_empty[tail_start..];
    let joined = tail.join("\n");
    let low = joined.to_ascii_lowercase();

    // Never confuse Rewind Conversation (triggered by double-Esc) with a usage modal.
    if low.contains("rewind conversation") {
        return false;
    }

    match agent {
        AgentKind::Agy => {
            // 1. Modern `agy 1.6.1+` bottom overlay: anchored by literal `└ Models & Quota`.
            if let Some(ov_idx) = tail.iter().rposition(|l| {
                l.starts_with('└') && l.to_ascii_lowercase().contains("models & quota")
            }) {
                let ov_low = tail[ov_idx..].join("\n").to_ascii_lowercase();
                if ov_low.contains("loading quota")
                    || ov_low.contains("quota summary")
                    || ov_low.contains("account:")
                    || ov_low.contains("gemini models")
                    || ov_low.contains("five hour limit")
                    || ov_low.contains("weekly limit")
                    || ov_low.contains("esc close")
                    || ov_low.contains("↑/↓ scroll")
                    || ov_low.contains('%')
                {
                    return true;
                }
            }

            // If the bottom status footer shows idle `? for shortcuts`, no modal overlay is open
            // (prevents false positives when chat scrollback prose mentions quota terms).
            let bottom_start = tail.len().saturating_sub(2);
            if tail[bottom_start..]
                .iter()
                .any(|l| l.to_ascii_lowercase().contains("? for shortcuts"))
            {
                return false;
            }

            // 2. Box-drawn `/usage` modal (`╭─ Usage ... ╰──╯` with `│` borders & `esc` dismiss cue).
            let has_box_chrome = tail
                .iter()
                .any(|l| l.starts_with('╭') || l.starts_with('┌') || l.starts_with('│'));
            let has_dismiss_cue = low.contains("esc to dismiss")
                || low.contains("esc to close")
                || low.contains("esc close")
                || low.contains("press esc");
            let has_quota_fields = low.contains("five hour limit")
                || low.contains("weekly limit")
                || low.contains("5-hour limit")
                || low.contains("model credits")
                || low.contains("loading quota")
                || low.contains("fetching usage")
                || (low.contains("gemini models") && low.contains('%'));
            has_box_chrome && has_dismiss_cue && has_quota_fields
        }
        AgentKind::Claude => {
            let bottom_start = tail.len().saturating_sub(2);
            let is_idle_footer = tail[bottom_start..]
                .iter()
                .any(|l| l.to_ascii_lowercase().contains("? for shortcuts"));
            let has_usage_content = (low.contains("current session") && low.contains("current week"))
                || (low.contains("usage") && low.contains("esc to") && low.contains('%'));
            let has_modal_cue = low.contains("esc")
                || low.contains("escape")
                || low.contains("close")
                || low.contains("dismiss")
                || low.contains('┌')
                || low.contains('╭')
                || low.contains('│');
            !is_idle_footer && has_usage_content && has_modal_cue
        }
        AgentKind::Codex => {
            let has_usage_content = (low.contains("5h") && low.contains("weekly") && low.contains('%'))
                || (low.contains("rate limit") && low.contains('%'));
            let has_modal_cue = low.contains("esc")
                || low.contains("escape")
                || low.contains("close")
                || low.contains("dismiss")
                || low.contains('┌')
                || low.contains('╭')
                || low.contains('│');
            has_usage_content && has_modal_cue
        }
        AgentKind::Omp | AgentKind::Pi | AgentKind::OpenCode | AgentKind::Hermes | AgentKind::Unknown => {
            false
        }
    }
}

fn is_composer_divider(line: &str) -> bool {
    let t = line.trim();
    t.chars().count() >= 8
        && t.chars()
            .all(|c| matches!(c, '─' | '═' | '━' | '╌' | '╍' | '┄' | '┅' | '-'))
}

fn strip_prompt_prefix(raw_line: &str) -> Option<&str> {
    let stripped = raw_line
        .trim_matches(|c: char| {
            matches!(
                c,
                '│' | '┃' | '║' | '┌' | '┐' | '└' | '┘' | '╭' | '╮' | '╰' | '╯' | '─' | '═'
            )
        })
        .trim();
    if let Some(rest) = stripped.strip_prefix('❯') {
        Some(rest)
    } else if let Some(rest) = stripped.strip_prefix('›') {
        Some(rest)
    } else if stripped == ">" {
        Some("")
    } else if let Some(rest) = stripped.strip_prefix("> ") {
        Some(rest)
    } else if stripped.eq_ignore_ascii_case("hermes>") {
        Some("")
    } else if stripped
        .get(..7)
        .is_some_and(|p| p.eq_ignore_ascii_case("hermes>"))
    {
        Some(&stripped[7..])
    } else {
        None
    }
}

fn is_prompt_placeholder(draft: &str) -> bool {
    let low = draft.trim().to_ascii_lowercase();
    low.is_empty()
        || low.starts_with("type a message")
        || low.starts_with("type your message")
        || low.starts_with("send a message")
        || low.starts_with("message ")
        || low.starts_with("ask anything")
        || low.starts_with("ask ")
        || low.starts_with("try \"")
        || low.starts_with("enter a prompt")
        || low.starts_with("what can i help")
        || low.starts_with("press enter")
        || low == "ready"
        || low.contains("for commands")
        || low.contains("for shortcuts")
        || low.contains("shift+tab to cycle")
        || low.contains("shift+tab to switch")
        || low.starts_with("auto mode:")
        || low.starts_with("accept-edits mode:")
        || low.starts_with("accept edits mode:")
        || low.starts_with("plan mode:")
        || low.starts_with("ask mode:")
        || low.starts_with("review mode:")
        || low.starts_with("default mode:")
        || low.starts_with("yolo mode:")
        || low.starts_with("bypass permissions")
}

/// Inspect the bottom prompt line of a live `libghostty-vt` screen and return any user-typed
/// draft text currently sitting in the agent's composer (ignoring empty placeholders).
/// Used to guarantee inner `/usage` probes never corrupt typed input or produce `/usage/usage`.
pub fn prompt_input_draft_text(plain_text: &str) -> Option<String> {
    let non_empty: Vec<&str> = plain_text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let start = non_empty.len().saturating_sub(18);
    let tail = &non_empty[start..];

    // Prefer the bounded composer box (bottom-most pair of horizontal dividers that encloses a
    // prompt-prefixed line). This ignores both slash-autocomplete menu items below the bottom
    // divider (e.g. `> /add-dir  Add a directory...`) and historical turns above the top divider,
    // and cleanly joins wrapped prompt placeholders on narrow screens (e.g. iPhone).
    let div_indices: Vec<usize> = tail
        .iter()
        .enumerate()
        .filter_map(|(i, l)| is_composer_divider(l).then_some(i))
        .collect();
    if div_indices.len() >= 2 {
        for pair in div_indices.windows(2).rev() {
            let (top, bot) = (pair[0], pair[1]);
            let inner = &tail[top + 1..bot];
            if let Some((pidx, first_rest)) = inner
                .iter()
                .enumerate()
                .find_map(|(i, l)| strip_prompt_prefix(l).map(|r| (i, r)))
            {
                let mut joined = first_rest.trim().to_string();
                for cont in &inner[pidx + 1..] {
                    let c = cont
                        .trim_matches(|ch: char| matches!(ch, '│' | '┃' | '║'))
                        .trim();
                    if !c.is_empty() {
                        if !joined.is_empty() {
                            joined.push(' ');
                        }
                        joined.push_str(c);
                    }
                }
                let draft = joined.trim();
                if draft.is_empty() || is_prompt_placeholder(draft) {
                    return None;
                }
                return Some(draft.to_string());
            }
        }
    }

    // Fallback for TUIs / single-line inputs without a two-divider composer box (e.g. Codex).
    let fallback_start = tail.len().saturating_sub(10);
    let mut divider_count = 0usize;
    for raw_line in tail[fallback_start..].iter().rev() {
        if is_composer_divider(raw_line) {
            divider_count += 1;
            if divider_count >= 2 {
                break;
            }
            continue;
        }
        let Some(rest) = strip_prompt_prefix(raw_line) else {
            continue;
        };
        let draft = rest.trim();
        if draft.is_empty() || is_prompt_placeholder(draft) {
            return None;
        }
        return Some(draft.to_string());
    }
    None
}

/// Parse `agy usage --json` output into normalized `5h` and `7d` [`QuotaWindow`]s
/// for the group matching `active_model` (Gemini models by default, or Claude/GPT when
/// using a third-party model).
pub fn parse_agy_usage_json(json_str: &str, active_model: Option<&str>) -> Option<Vec<QuotaWindow>> {
    let trimmed = json_str.trim();
    let json_start = trimmed.find('{')?;
    let val: serde_json::Value = serde_json::from_str(&trimmed[json_start..]).ok()?;
    let groups = val
        .get("command")
        .and_then(|c| c.get("data"))
        .and_then(|d| d.get("groups"))
        .and_then(|g| g.as_array())?;
    if groups.is_empty() {
        return None;
    }

    let wants_third_party = is_agy_third_party_model(active_model);

    let chosen = groups
        .iter()
        .find(|g| {
            let name = g
                .get("name")
                .and_then(|n| n.as_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            if wants_third_party {
                name.contains("claude") || name.contains("gpt") || name.contains("3p")
            } else {
                name.contains("gemini")
            }
        })
        .or_else(|| groups.first())?;

    let buckets = chosen.get("buckets").and_then(|b| b.as_array())?;
    let mut five_h: Option<QuotaWindow> = None;
    let mut weekly: Option<QuotaWindow> = None;
    let mut other: Vec<QuotaWindow> = Vec::new();

    for bucket in buckets {
        let rem = bucket
            .get("remaining_fraction")
            .and_then(|r| r.as_f64())?;
        let used = ((1.0 - rem.clamp(0.0, 1.0)) * 100.0).round().clamp(0.0, 100.0) as u8;
        let win = bucket
            .get("window")
            .and_then(|w| w.as_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let name = bucket
            .get("name")
            .and_then(|n| n.as_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let reset_hint = bucket
            .get("description")
            .and_then(|d| d.as_str())
            .and_then(extract_agy_refresh_hint);

        if win == "5h" || name.contains("five hour") || name.contains("5-hour") || name.contains("5h") {
            five_h = Some(QuotaWindow {
                label: "5h".to_string(),
                used_percent: used,
                reset_hint,
            });
        } else if win == "weekly" || win == "7d" || name.contains("weekly") || name.contains("7-day") {
            weekly = Some(QuotaWindow {
                label: "7d".to_string(),
                used_percent: used,
                reset_hint,
            });
        } else if !win.is_empty() {
            other.push(QuotaWindow {
                label: win,
                used_percent: used,
                reset_hint,
            });
        }
    }

    let mut out = Vec::new();
    if let Some(q) = five_h {
        out.push(q);
    }
    if let Some(q) = weekly {
        out.push(q);
    }
    out.extend(other);
    if out.is_empty() {
        None
    } else {
        Some(out)
    }
}

fn extract_agy_refresh_hint(desc: &str) -> Option<String> {
    // e.g. "You have used some of your 5-hour limit, it will fully refresh in 1 hour, 13 minutes."
    let idx = desc.to_ascii_lowercase().find("refresh in ")?;
    let rest = desc[idx + "refresh in ".len()..].trim().trim_end_matches('.');
    let mut parts: Vec<String> = Vec::new();
    for seg in rest.split(',') {
        let mut toks = seg.trim().split_whitespace();
        let Some(num) = toks.next() else { continue };
        let Some(unit) = toks.next() else { continue };
        if !num.chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        let u = unit.to_ascii_lowercase();
        if u.starts_with("day") {
            parts.push(format!("{num}d"));
        } else if u.starts_with("hour") || u.starts_with("hr") {
            parts.push(format!("{num}h"));
        } else if u.starts_with("min") {
            parts.push(format!("{num}m"));
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join(""))
    }
}

fn extract_reset_line_hint(line: &str) -> Option<String> {
    // Examples:
    //   "Resets 8:59pm (Asia/Shanghai)" -> "8:59pm"
    //   "Resets Dec 24 at 5:59pm (Asia/Shanghai)" -> "Dec 24"
    //   "Resets in 2h 15m" -> "2h 15m"
    //   "Refreshes in 1h 13m" -> "1h 13m"
    let trimmed = line.trim();
    let rest = trimmed
        .strip_prefix("Resets")
        .or_else(|| trimmed.strip_prefix("resets"))
        .or_else(|| trimmed.strip_prefix("Refreshes"))
        .or_else(|| trimmed.strip_prefix("refreshes"))?
        .trim()
        .trim_start_matches(':')
        .trim();
    let rest = rest
        .strip_prefix("in ")
        .or_else(|| rest.strip_prefix("on "))
        .unwrap_or(rest)
        .trim();
    let before_paren = rest.split('(').next().unwrap_or(rest).trim();
    let compact = before_paren.split(" at ").next().unwrap_or(before_paren).trim();
    if compact.is_empty() || compact.len() > 32 {
        None
    } else {
        Some(compact.to_string())
    }
}

/// Merge JSONL-derived usage with live VT status-bar metrics and fill context percentage
/// from known model window sizes when exact context tokens are available.
pub fn merge_usage(
    base: Option<AgentUsageSummary>,
    vt: AgentUsageSummary,
    fallback_model: Option<&str>,
    agent: AgentKind,
) -> Option<AgentUsageSummary> {
    let orig_model = base
        .as_ref()
        .and_then(|b| b.model.clone())
        .or_else(|| fallback_model.map(String::from));
    let mut merged = base.unwrap_or_default();
    if let Some(vt_model) = vt.model {
        if vt_model.eq_ignore_ascii_case("orchestrator") {
            if let Some(ref orig) = orig_model {
                if extract_orchestrator_variant(orig).is_some() {
                    merged.model = Some(format_orchestrator_model_name(Some(orig)));
                } else {
                    merged.model = Some(vt_model);
                }
            } else {
                merged.model = Some(vt_model);
            }
        } else {
            merged.model = Some(vt_model);
        }
    } else if merged.model.is_none() {
        merged.model = fallback_model.map(String::from);
    }
    if vt.thinking_level.is_some() {
        merged.thinking_level = vt.thinking_level;
    }
    if merged.thinking_level.is_none() {
        merged.thinking_level = merged
            .model
            .as_deref()
            .and_then(infer_thinking_level_from_model)
            .or_else(|| orig_model.as_deref().and_then(infer_thinking_level_from_model));
    }
    if vt.mode_label.is_some() {
        merged.mode_label = vt.mode_label;
    }
    if merged.plan_label.is_none() {
        merged.plan_label = vt.plan_label;
    }
    if merged.cost_label.is_none() {
        merged.cost_label = vt.cost_label;
    }
    if let Some(vt_ctx) = vt.context_percent {
        merged.context_percent = Some(vt_ctx);
    }
    for qw in vt.quota_windows {
        if !merged.quota_windows.iter().any(|w| w.label == qw.label) {
            merged.quota_windows.push(qw);
        }
    }
    if merged.context_window.is_none() {
        merged.context_window = default_context_window_for_model(merged.model.as_deref(), agent);
    }
    if merged.context_percent.is_none() && merged.context_tokens > 0 {
        if let Some(win) = merged.context_window.filter(|&w| w > 0) {
            let pct = ((merged.context_tokens as f64 / win as f64) * 100.0)
                .round()
                .clamp(0.0, 100.0) as u8;
            merged.context_percent = Some(pct);
        }
    }
    if merged.is_empty() {
        None
    } else {
        Some(merged)
    }
}

fn is_progress_bar_line(line: &str) -> bool {
    let mut glyphs = 0usize;
    for ch in line.chars() {
        if matches!(ch, '█' | '░' | '▓' | '▒' | '▰' | '▱') {
            glyphs += 1;
            if glyphs >= 6 {
                return true;
            }
        }
    }
    false
}

/// Extract percentage from a quota progress-bar line whose trailing `%` (and possibly decimal
/// digits) was clipped at the right terminal edge — e.g. `agy 1.6.4+` on `<= 64`-col terminals:
/// `[█████████████████████████████████████████████████░] 98.17`
/// `[██████████████████████████████████████████████████] 100.0`
/// `[███████████████████████████░] 98.`
fn find_bar_clipped_percent_value(line: &str) -> Option<u8> {
    let mut filled = 0usize;
    let mut empty = 0usize;
    for ch in line.chars() {
        match ch {
            '█' | '▓' | '▰' => filled += 1,
            '░' | '▒' | '▱' => empty += 1,
            _ => {}
        }
    }
    let total = filled + empty;
    if total < 6 {
        return None;
    }
    let bar_pct = (filled as f32 / total as f32) * 100.0;

    if let Some(after_bracket) = line.rsplit(']').next() {
        let token = after_bracket
            .trim()
            .split_whitespace()
            .next()
            .unwrap_or("")
            .trim_end_matches(['%', '.']);
        if !token.is_empty() && token.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
            if let Ok(val) = token.parse::<f32>() {
                if (0.0..=100.0).contains(&val) {
                    // Guard against mid-integer clipping (e.g. `98.17%` clipped to `9`):
                    // if the parsed number diverges sharply from the rendered bar fill ratio,
                    // prefer the bar ratio instead of an obviously truncated prefix digit.
                    if total >= 10 && (val - bar_pct).abs() > 12.0 {
                        return Some(bar_pct.round().clamp(0.0, 100.0) as u8);
                    }
                    return Some(val.round().clamp(0.0, 100.0) as u8);
                }
            }
        }
    }

    // Extreme narrow viewport where the entire numeric label after `]` was clipped off.
    if total >= 10 {
        Some(bar_pct.round().clamp(0.0, 100.0) as u8)
    } else {
        None
    }
}

fn find_percent_value(s: &str) -> Option<u8> {
    let bytes = s.as_bytes();
    for (idx, &b) in bytes.iter().enumerate() {
        if b != b'%' || idx == 0 {
            continue;
        }
        let mut end = idx;
        while end > 0 && bytes[end - 1] == b' ' {
            end -= 1;
        }
        let mut start = end;
        while start > 0 && (bytes[start - 1].is_ascii_digit() || bytes[start - 1] == b'.') {
            start -= 1;
        }
        if start < end {
            if let Ok(val) = s[start..end].parse::<f32>() {
                if (0.0..=100.0).contains(&val) {
                    return Some(val.round().clamp(0.0, 100.0) as u8);
                }
            }
        }
    }
    None
}

fn find_dollar_amount(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    for (idx, &b) in bytes.iter().enumerate() {
        if b != b'$' || idx + 1 >= bytes.len() || !bytes[idx + 1].is_ascii_digit() {
            continue;
        }
        let mut end = idx + 1;
        let mut seen_dot = false;
        while end < bytes.len() {
            let c = bytes[end];
            if c.is_ascii_digit() {
                end += 1;
            } else if c == b'.' && !seen_dot {
                seen_dot = true;
                end += 1;
            } else {
                break;
            }
        }
        if seen_dot && end > idx + 2 {
            return Some(s[idx..end].to_string());
        }
    }
    None
}

fn extract_inline_reset_hint(line: &str) -> Option<String> {
    let low = line.to_ascii_lowercase();
    for needle in ["refreshes in ", "resets in ", "refreshes ", "resets "] {
        if let Some(pos) = low.find(needle) {
            if let Some(hint) = extract_reset_line_hint(&line[pos..]) {
                return Some(hint);
            }
        }
    }
    None
}

fn extract_paren_hint(s: &str) -> Option<String> {
    let start = s.find('(')?;
    let rest = &s[start + 1..];
    let end = rest.find(')')?;
    let inner = rest[..end].trim();
    if inner.is_empty() || inner.len() > 24 {
        None
    } else {
        Some(inner.to_string())
    }
}

/// Map a normalized quick-input token (from `AgentApprovalOption.input_seq` or toolbar)
/// into raw PTY bytes suitable for `HostCommand::WriteBlock`.
pub fn resolve_quick_input_bytes(seq: &str) -> &str {
    match seq {
        "enter" => "\r",
        "esc" => "\x1b",
        "yes" => "y\r",
        "no" => "n\r",
        "up" => "\x1b[A",
        "down" => "\x1b[B",
        "right" => "\x1b[C",
        "left" => "\x1b[D",
        "tab" => "\t",
        "shift_tab" => "\x1b[Z",
        "space" => " ",
        "backspace" => "\x7f",
        "ctrl_c" => "\x03",
        "ctrl_l" => "\x0c",
        "alt_m" => "\x1bm",
        other => other,
    }
}

/// Extract a structured permission/approval & diff card from the live VT screen and/or
/// the latest unreturned tool call in the transcript when the pane is `blocked`.
pub fn extract_pending_approval(
    plain_vt: Option<&str>,
    _agent: AgentKind,
    turns: &[AgentTurn],
    status_title: Option<&str>,
    status_msg: Option<&str>,
) -> Option<AgentPendingApproval> {
    // 1. Inspect the latest unreturned tool call in the last turn (if flushed before blocking)
    let pending_call: Option<&AgentToolCall> = turns.last().and_then(|turn| {
        turn.timeline.iter().rev().find_map(|block| match block {
            TimelineBlock::StepGroup { tool_calls, .. } => tool_calls
                .iter()
                .rev()
                .find(|tc| tc.output_preview.is_none()),
            TimelineBlock::AgentNote { .. } => None,
        })
    });

    let mut tool_name = pending_call
        .map(|tc| short_approval_tool_name(tc))
        .unwrap_or_default();
    let file_path: Option<String> = pending_call.and_then(|tc| {
        if matches!(tc.category, ToolCategory::WriteFile | ToolCategory::ReadFile)
            && !tc.title.trim().is_empty()
        {
            Some(tc.title.trim().to_string())
        } else {
            None
        }
    });
    let mut command_preview: Option<String> = pending_call.and_then(|tc| {
        if tc.category == ToolCategory::Command {
            let p = if !tc.input_preview.trim().is_empty() {
                tc.input_preview.trim()
            } else {
                tc.title.trim()
            };
            if !p.is_empty() {
                Some(truncate_multiline(p, 6, 420))
            } else {
                None
            }
        } else {
            None
        }
    });
    let mut diff_preview: Option<String> = pending_call
        .and_then(|tc| tc.diff_preview.as_deref())
        .map(|d| truncate_multiline(d, 26, 2200))
        .filter(|d| !d.trim().is_empty());

    let mut options: Vec<AgentApprovalOption> = Vec::new();
    let mut vt_summary: Option<String> = None;

    if let Some(plain) = plain_vt {
        let lines: Vec<&str> = plain
            .lines()
            .map(|l| l.trim_end())
            .filter(|l| !l.trim().is_empty())
            .collect();
        let window_start = lines.len().saturating_sub(36);
        let tail = &lines[window_start..];

        // 2a. Parse numbered interactive menu options (e.g. `❯ 1. Yes`, `2. Yes, allow all...`, `3. No`)
        let mut first_opt_idx: Option<usize> = None;
        for (idx, line) in tail.iter().enumerate() {
            if let Some((num, label, is_selected)) = parse_numbered_approval_option(line) {
                if first_opt_idx.is_none() {
                    first_opt_idx = Some(idx);
                }
                let style = classify_approval_option_style(&label);
                let seq = if is_selected && num == 1 {
                    "enter".to_string()
                } else {
                    num.to_string()
                };
                if !options.iter().any(|o| o.input_seq == seq) {
                    options.push(AgentApprovalOption {
                        label: compact_option_label(&label),
                        input_seq: seq,
                        style: style.to_string(),
                    });
                }
            }
        }

        let body_end = first_opt_idx.unwrap_or(tail.len());
        let body = &tail[..body_end];

        // 2b. Infer tool kind & question summary from VT lines above options
        for line in body.iter().rev() {
            let trimmed = strip_box_chrome(line);
            if trimmed.is_empty() {
                continue;
            }
            let low = trimmed.to_ascii_lowercase();
            if tool_name.is_empty() {
                if low.contains("bash command")
                    || low.contains("run command")
                    || low.contains("shell command")
                    || low.contains("execute command")
                {
                    tool_name = "Bash".to_string();
                } else if low.contains("edit file")
                    || low.contains("update(")
                    || low.contains("apply patch")
                    || low.contains("make this edit")
                {
                    tool_name = "Edit".to_string();
                } else if low.contains("write file") || low.contains("create file") {
                    tool_name = "Write".to_string();
                } else if low.contains("mcp") {
                    tool_name = "MCP".to_string();
                } else if low.contains("web") || low.contains("fetch") {
                    tool_name = "Web".to_string();
                }
            }
            if vt_summary.is_none()
                && (trimmed.ends_with('?')
                    || low.contains("do you want to")
                    || low.contains("would you like to")
                    || low.contains("allow ")
                    || low.contains("approve "))
            {
                vt_summary = Some(truncate_single_line(&trimmed, 110));
            }
        }

        // 2c. Extract inline diff lines from VT when transcript hasn't flushed diff_preview yet
        if diff_preview.is_none() {
            let mut diff_lines: Vec<String> = Vec::new();
            let mut has_add_or_del = false;
            for line in body {
                if let Some((normalized, is_change)) = parse_vt_diff_line(line) {
                    if is_change {
                        has_add_or_del = true;
                    }
                    diff_lines.push(normalized);
                }
            }
            if has_add_or_del && !diff_lines.is_empty() {
                if diff_lines.len() > 26 {
                    diff_lines = diff_lines[diff_lines.len() - 26..].to_vec();
                }
                diff_preview = Some(diff_lines.join("\n"));
                if tool_name.is_empty() {
                    tool_name = "Edit".to_string();
                }
            }
        }

        // 2d. Extract inline shell command preview from VT if not already populated
        if command_preview.is_none() && diff_preview.is_none() {
            let mut cmd_lines: Vec<String> = Vec::new();
            let mut capturing = false;
            for line in body {
                let trimmed = strip_box_chrome(line);
                if trimmed.is_empty() {
                    if capturing && !cmd_lines.is_empty() {
                        break;
                    }
                    continue;
                }
                let low = trimmed.to_ascii_lowercase();
                if low.contains("bash command")
                    || low.contains("run command")
                    || low.contains("shell command")
                    || low.contains("execute command")
                    || low.starts_with("command:")
                {
                    if let Some(rest) = trimmed.split_once(':').map(|(_, r)| r.trim()).filter(|r| !r.is_empty()) {
                        cmd_lines.push(rest.to_string());
                    }
                    capturing = true;
                    continue;
                }
                if let Some(after_dollar) = trimmed.strip_prefix("$ ").or_else(|| trimmed.strip_prefix("% ")) {
                    if !after_dollar.trim().is_empty() {
                        cmd_lines.push(after_dollar.trim().to_string());
                        capturing = true;
                        continue;
                    }
                }
                if capturing {
                    if trimmed.ends_with('?') || low.starts_with("do you want") || low.starts_with("would you like") {
                        break;
                    }
                    cmd_lines.push(trimmed);
                    if cmd_lines.len() >= 5 {
                        break;
                    }
                }
            }
            if !cmd_lines.is_empty() {
                command_preview = Some(truncate_multiline(&cmd_lines.join("\n"), 5, 420));
                if tool_name.is_empty() {
                    tool_name = "Bash".to_string();
                }
            }
        }
    }

    if tool_name.is_empty() {
        tool_name = "Approval".to_string();
    }

    if options.is_empty() {
        options = vec![
            AgentApprovalOption {
                label: "Approve".to_string(),
                input_seq: "enter".to_string(),
                style: "approve".to_string(),
            },
            AgentApprovalOption {
                label: "Yes".to_string(),
                input_seq: "yes".to_string(),
                style: "allow_session".to_string(),
            },
            AgentApprovalOption {
                label: "Reject".to_string(),
                input_seq: "no".to_string(),
                style: "reject".to_string(),
            },
            AgentApprovalOption {
                label: "Esc".to_string(),
                input_seq: "esc".to_string(),
                style: "neutral".to_string(),
            },
        ];
    }

    let summary = vt_summary
        .or_else(|| status_title.map(str::trim).filter(|s| !s.is_empty()).map(str::to_string))
        .or_else(|| file_path.clone())
        .or_else(|| status_msg.map(str::trim).filter(|s| !s.is_empty()).map(str::to_string))
        .unwrap_or_else(|| "Waiting for approval".to_string());

    Some(AgentPendingApproval {
        tool_name,
        summary,
        command_preview,
        file_path,
        diff_preview,
        options,
    })
}

fn short_approval_tool_name(tc: &AgentToolCall) -> String {
    match tc.category {
        ToolCategory::Command => "Bash".to_string(),
        ToolCategory::WriteFile => {
            let low = tc.name.to_ascii_lowercase();
            if low.contains("write") || low.contains("create") {
                "Write".to_string()
            } else {
                "Edit".to_string()
            }
        }
        ToolCategory::ReadFile => "Read".to_string(),
        ToolCategory::Web => "Web".to_string(),
        ToolCategory::Search => "Search".to_string(),
        ToolCategory::Subagent => "Agent".to_string(),
        _ => {
            let n = tc.name.trim();
            if n.is_empty() {
                "Tool".to_string()
            } else {
                n.chars().take(18).collect()
            }
        }
    }
}

fn strip_box_chrome(line: &str) -> String {
    line.trim()
        .trim_matches(|c: char| matches!(c, '│' | '┃' | '║' | '╭' | '╮' | '╰' | '╯' | '┌' | '┐' | '└' | '┘' | '─' | '━' | '═'))
        .trim()
        .to_string()
}

fn parse_numbered_approval_option(raw: &str) -> Option<(u8, String, bool)> {
    let mut s = strip_box_chrome(raw);
    let mut is_selected = false;
    for prefix in ["❯", "›", "▸", "●", "▶", ">"] {
        if let Some(rest) = s.strip_prefix(prefix) {
            is_selected = true;
            s = rest.trim_start().to_string();
            break;
        }
    }
    let bytes = s.as_bytes();
    if bytes.len() < 3 {
        return None;
    }
    let digit = bytes[0];
    if !(b'1'..=b'5').contains(&digit) {
        return None;
    }
    if bytes[1] != b'.' && bytes[1] != b')' {
        return None;
    }
    let label = s[2..].trim();
    if label.is_empty() {
        return None;
    }
    // Guard against numbered prose/lists that aren't approval choices unless plausible
    let low = label.to_ascii_lowercase();
    let looks_like_choice = is_selected
        || low.starts_with("yes")
        || low.starts_with("no")
        || low.starts_with("allow")
        || low.starts_with("always")
        || low.starts_with("approve")
        || low.starts_with("accept")
        || low.starts_with("deny")
        || low.starts_with("reject")
        || low.starts_with("cancel")
        || low.starts_with("skip")
        || low.starts_with("trust")
        || low.contains("don't ask")
        || low.contains("allow ")
        || low.contains("proceed")
        || low.contains("differently");
    if !looks_like_choice {
        return None;
    }
    Some((digit - b'0', label.to_string(), is_selected))
}

fn classify_approval_option_style(label: &str) -> &'static str {
    let low = label.to_ascii_lowercase();
    if low.starts_with("no")
        || low.contains("deny")
        || low.contains("reject")
        || low.contains("cancel")
        || low.contains("decline")
        || low.contains("abort")
    {
        "reject"
    } else if low.contains("always")
        || low.contains("don't ask")
        || low.contains("do not ask")
        || low.contains("session")
        || low.contains("all edits")
        || low.contains("for this")
    {
        "allow_session"
    } else if low.starts_with("yes")
        || low.contains("allow")
        || low.contains("approve")
        || low.contains("accept")
        || low.contains("proceed")
        || low.contains("confirm")
        || low.contains("trust")
    {
        "approve"
    } else {
        "neutral"
    }
}

fn compact_option_label(raw: &str) -> String {
    let trimmed = raw
        .trim()
        .trim_end_matches("(esc)")
        .trim_end_matches("(Esc)")
        .trim();
    let low = trimmed.to_ascii_lowercase();
    if low.starts_with("yes, allow all edits") || low.starts_with("yes, and don't ask again") {
        return "Always allow".to_string();
    }
    if low.starts_with("no, and tell") || low.starts_with("no, tell") {
        return "Reject".to_string();
    }
    truncate_single_line(trimmed, 38)
}

fn parse_vt_diff_line(raw: &str) -> Option<(String, bool)> {
    let cleaned = strip_box_chrome(raw);
    if cleaned.is_empty() {
        return None;
    }
    // Standard unified diff hunk/add/remove
    if cleaned.starts_with("@@ ") {
        return Some((cleaned, false));
    }
    if cleaned.starts_with('+') && !cleaned.starts_with("+++") {
        return Some((cleaned, true));
    }
    if cleaned.starts_with('-') && !cleaned.starts_with("---") && !cleaned.starts_with("-- ") {
        // Avoid horizontal rule dashes (`----`)
        if cleaned.chars().all(|c| c == '-' || c == ' ') {
            return None;
        }
        return Some((cleaned, true));
    }
    // Claude Code numbered diff lines: e.g. `42 +  let x = 1;` or `42 -  let x = 0;`
    let mut chars = cleaned.chars().peekable();
    let mut digits = String::new();
    while let Some(&c) = chars.peek() {
        if c.is_ascii_digit() {
            digits.push(c);
            chars.next();
        } else {
            break;
        }
    }
    if !digits.is_empty() && digits.len() <= 6 {
        let rest: String = chars.collect();
        let rest_trim = rest.trim_start();
        if let Some(code) = rest_trim.strip_prefix('+') {
            return Some((format!("+{digits:>4} {code}"), true));
        }
        if let Some(code) = rest_trim.strip_prefix('-') {
            return Some((format!("-{digits:>4} {code}"), true));
        }
    }
    None
}

fn truncate_single_line(s: &str, max_chars: usize) -> String {
    let mut out: String = s.chars().take(max_chars).collect();
    if s.chars().count() > max_chars {
        out.push('…');
    }
    out
}

fn truncate_multiline(s: &str, max_lines: usize, max_chars: usize) -> String {
    let mut lines: Vec<&str> = s.lines().collect();
    if lines.len() > max_lines {
        lines.truncate(max_lines);
    }
    let joined = lines.join("\n");
    truncate_single_line(&joined, max_chars)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_distinctive_fingerprints_ignoring_tui_chrome() {
        let screen = r#"
╭────────────────────────────────────╮
│ ✳ Fix mobile markdown table layout │
╰────────────────────────────────────╯
  ? for shortcuts · shift+tab to cycle · esc to interrupt
  I updated AgentMarkdownView to parse GFM pipe tables cleanly.
  ❯ 目前md表格没有正确渲染
"#;
        let fps = extract_screen_fingerprints(screen);
        assert!(fps.iter().any(|f| f.contains("目前md表格没有正确渲染")));
        assert!(fps.iter().any(|f| f.contains("AgentMarkdownView")));
        assert!(!fps.iter().any(|f| f.contains("shortcuts")));
    }

    #[test]
    fn classifies_slash_commands_and_scrapes_vt_subscription_usage() {
        assert_eq!(classify_slash_command("/model"), Some(SlashCommandKind::Interactive));
        assert_eq!(classify_slash_command("/clear"), Some(SlashCommandKind::SessionReset));
        assert_eq!(classify_slash_command("/exit"), Some(SlashCommandKind::Exit));
        assert_eq!(classify_slash_command("/quit"), Some(SlashCommandKind::Exit));
        assert_eq!(classify_slash_command("/plan build auth"), Some(SlashCommandKind::Prompt));
        assert_eq!(classify_slash_command("hello /model"), None);

        let claude_vt = "Claude Max · Opus 4.6 · ctx 42% · 5h: 34% (2h15m) · 7d: 58% · $0.00";
        let u = extract_vt_usage_and_limits(claude_vt, AgentKind::Claude);
        assert_eq!(u.plan_label.as_deref(), Some("Max"));
        assert_eq!(u.context_percent, Some(42));
        assert_eq!(u.cost_label.as_deref(), Some("$0.00"));
        assert_eq!(u.quota_windows.len(), 2);
        assert_eq!(u.quota_windows[0].label, "5h");
        assert_eq!(u.quota_windows[0].used_percent, 34);
        assert_eq!(u.quota_windows[0].reset_hint.as_deref(), Some("2h15m"));
        assert_eq!(u.quota_windows[1].label, "7d");
        assert_eq!(u.quota_windows[1].used_percent, 58);

        let codex_vt = "ChatGPT Plus · 62% context left · 5h limit: 75% left · weekly: 80% left";
        let cu = extract_vt_usage_and_limits(codex_vt, AgentKind::Codex);
        assert_eq!(cu.plan_label.as_deref(), Some("Plus"));
        assert_eq!(cu.context_percent, Some(38));
        assert_eq!(cu.quota_windows.len(), 2);
        assert_eq!(cu.quota_windows[0].used_percent, 25);
        assert_eq!(cu.quota_windows[1].used_percent, 20);

        // Multi-line Claude Code `/usage` dialog
        let claude_usage_dialog = r#"
  Settings:  Status   Config   Usage  (tab to cycle)

  Current session
  ████████████░░░░░░░░░░░░░░░░░░  38% used
  Resets 8:59pm (Asia/Shanghai)

  Current week (all models)
  ██████░░░░░░░░░░░░░░░░░░░░░░░░  22% used
  Resets Dec 24 at 5:59pm (Asia/Shanghai)

  Current week (Sonnet only)
  ██░░░░░░░░░░░░░░░░░░░░░░░░░░░░  8% used
  Resets Dec 24 at 5:59pm (Asia/Shanghai)
"#;
        let du = extract_vt_usage_and_limits(claude_usage_dialog, AgentKind::Claude);
        assert_eq!(du.quota_windows.len(), 2);
        assert_eq!(du.quota_windows[0].label, "5h");
        assert_eq!(du.quota_windows[0].used_percent, 38);
        assert_eq!(du.quota_windows[0].reset_hint.as_deref(), Some("8:59pm"));
        assert_eq!(du.quota_windows[1].label, "7d");
        assert_eq!(du.quota_windows[1].used_percent, 22);
        assert_eq!(du.quota_windows[1].reset_hint.as_deref(), Some("Dec 24"));

        // Real `agy usage --json` output
        let agy_json = r#"{"status":"SUCCESS","command":{"name":"usage","data":{"groups":[{"name":"Gemini Models","buckets":[{"id":"gemini-weekly","name":"Weekly Limit Remaining","description":"You have used some of your weekly limit, it will fully refresh in 22 hours, 5 minutes.","window":"weekly","remaining_fraction":0.18},{"id":"gemini-5h","name":"Five Hour Limit Remaining","description":"You have used some of your 5-hour limit, it will fully refresh in 1 hour, 13 minutes.","window":"5h","remaining_fraction":0.92}]},{"name":"Claude and GPT models","buckets":[{"id":"3p-weekly","window":"weekly","remaining_fraction":0.5},{"id":"3p-5h","window":"5h","remaining_fraction":1.0}]}]}}}"#;
        let gq = parse_agy_usage_json(agy_json, Some("gemini-4-neon-high")).unwrap();
        assert_eq!(gq.len(), 2);
        assert_eq!(gq[0].label, "5h");
        assert_eq!(gq[0].used_percent, 8);
        assert_eq!(gq[0].reset_hint.as_deref(), Some("1h13m"));
        assert_eq!(gq[1].label, "7d");
        assert_eq!(gq[1].used_percent, 82);
        assert_eq!(gq[1].reset_hint.as_deref(), Some("22h5m"));

        let cq = parse_agy_usage_json(agy_json, Some("claude-opus-5.5")).unwrap();
        assert_eq!(cq[0].label, "5h");
        assert_eq!(cq[0].used_percent, 0);
        assert_eq!(cq[1].label, "7d");
        assert_eq!(cq[1].used_percent, 50);

        // `agy usage` plain text output in VT
        let agy_vt = "Quota:\nGemini Models          Weekly Limit Remaining     18%   2026-12-20 06:44 CST\nGemini Models          Five Hour Limit Remaining  92%   2026-12-19 09:52 CST\nClaude and GPT models  Weekly Limit Remaining     50%\n";
        let avu = extract_vt_usage_and_limits(agy_vt, AgentKind::Agy);
        assert_eq!(avu.quota_windows.len(), 2);
        assert_eq!(avu.quota_windows.iter().find(|w| w.label == "7d").unwrap().used_percent, 82);
        assert_eq!(avu.quota_windows.iter().find(|w| w.label == "5h").unwrap().used_percent, 8);
    }

    #[test]
    fn parses_and_scores_at_file_mentions() {
        assert_eq!(active_at_mention("@"), Some((0, "")));
        assert_eq!(active_at_mention("check @panes"), Some((6, "panes")));
        assert_eq!(active_at_mention("email user@example.com"), None);
        assert_eq!(active_at_mention("done @panes.rs "), None);
        assert_eq!(
            format_at_mention_replacement("check @pan", 6, "src/ui/workspace/panes.rs"),
            "check @src/ui/workspace/panes.rs "
        );
        assert_eq!(
            format_at_mention_replacement("@", 0, "docs/my file.md"),
            "@\"docs/my file.md\" "
        );

        let files = vec![
            "Cargo.toml".to_string(),
            "src/ui/workspace/panes.rs".to_string(),
            "src/ui/workspace/agent_chat.rs".to_string(),
            "iOS/Retty/UI/AgentChatView.swift".to_string(),
        ];
        let m = filter_file_mentions(&files, "panes", 5);
        assert_eq!(m.len(), 1);
        assert_eq!(m[0].name, "panes.rs");
        assert_eq!(m[0].parent, "src/ui/workspace");

        let fuzzy = filter_file_mentions(&files, "acv", 5);
        assert_eq!(fuzzy[0].name, "AgentChatView.swift");
    }

    #[test]
    fn detect_pane_agent_clears_after_agent_exits_to_idle_shell() {
        use crate::rex::protocol::ProgramStatus;

        // While running `agy`: detected as Agy
        let running = BlockMeta {
            process: Some("agy".to_string()),
            title: "Antigravity ~/proj/retty".to_string(),
            ..Default::default()
        };
        assert_eq!(detect_pane_agent(Some(&running)), AgentKind::Agy);

        // After `/exit` back to `zsh` with stale OSC title & stale `done` status: must return Unknown
        let exited_to_shell = BlockMeta {
            process: Some("zsh".to_string()),
            argv0: Some("-zsh".to_string()),
            title: "Antigravity ~/proj/retty".to_string(),
            statuses: vec![ProgramStatus {
                app: Some("agy".to_string()),
                state: "done".to_string(),
                ..Default::default()
            }],
            ..Default::default()
        };
        assert_eq!(detect_pane_agent(Some(&exited_to_shell)), AgentKind::Unknown);

        // ConPTY edge case: process reports `pwsh` but status is actively `working`
        let active_conpty = BlockMeta {
            process: Some("pwsh.exe".to_string()),
            statuses: vec![ProgramStatus {
                app: Some("claude".to_string()),
                state: "working".to_string(),
                ..Default::default()
            }],
            ..Default::default()
        };
        assert_eq!(detect_pane_agent(Some(&active_conpty)), AgentKind::Claude);
    }

    #[test]
    fn extracts_pending_approval_options_command_and_diff() {
        let claude_edit_vt = "\
Edit file src/app.rs
  41   let a = 1;
  42 - let b = old();
  42 + let b = new();
Do you want to make this edit to src/app.rs?
❯ 1. Yes
  2. Yes, allow all edits during this session
  3. No, and tell Claude what to do differently (esc)";

        let appr = extract_pending_approval(
            Some(claude_edit_vt),
            AgentKind::Claude,
            &[],
            Some("Waiting for edit approval"),
            None,
        )
        .expect("should parse approval card");
        assert_eq!(appr.tool_name, "Edit");
        assert_eq!(appr.options.len(), 3);
        assert_eq!(appr.options[0].input_seq, "enter");
        assert_eq!(appr.options[0].style, "approve");
        assert_eq!(appr.options[1].input_seq, "2");
        assert_eq!(appr.options[1].style, "allow_session");
        assert_eq!(appr.options[1].label, "Always allow");
        assert_eq!(appr.options[2].input_seq, "3");
        assert_eq!(appr.options[2].style, "reject");
        let diff = appr.diff_preview.as_deref().unwrap_or("");
        assert!(diff.contains("-  42"), "diff={diff}");
        assert!(diff.contains("+  42"), "diff={diff}");

        let codex_bash_vt = "\
Bash command
$ cargo test --workspace
Would you like to run the following command?
❯ 1. Yes, proceed
  2. Yes, and don't ask again for cargo test
  3. No, and tell Codex what to do differently";
        let bash = extract_pending_approval(
            Some(codex_bash_vt),
            AgentKind::Codex,
            &[],
            None,
            None,
        )
        .expect("should parse bash approval");
        assert_eq!(bash.tool_name, "Bash");
        assert_eq!(bash.command_preview.as_deref(), Some("cargo test --workspace"));
        assert_eq!(bash.options.len(), 3);
    }

    #[test]
    fn parses_multiline_agy_usage_overlay_by_active_model() {
        let agy_modal = "\
╭─ Usage ──────────────────────────────────────────╮
│ Gemini Models                                    │
│   Five Hour Limit Remaining                      │
│   █████████░  92%                                │
│   Refreshes in 1h 13m                            │
│   Weekly Limit Remaining                         │
│   ██░░░░░░░░  18%                                │
│   Refreshes in 22h 5m                            │
│ Claude and GPT models                            │
│   Five Hour Limit Remaining                      │
│   ██████████  100%                               │
│   Weekly Limit Remaining                         │
│   █████░░░░░  50%                                │
│ Press Esc to close                               │
╰──────────────────────────────────────────────────╯";

        assert!(looks_like_usage_overlay(agy_modal, AgentKind::Agy));
        assert!(!looks_like_usage_overlay("❯ ready", AgentKind::Agy));

        let gemini = extract_vt_usage_and_limits_for_model(
            agy_modal,
            AgentKind::Agy,
            Some("gemini-4-neon-high"),
        );
        assert_eq!(gemini.quota_windows.len(), 2);
        assert_eq!(gemini.quota_windows[0].label, "5h");
        assert_eq!(gemini.quota_windows[0].used_percent, 8);
        assert_eq!(gemini.quota_windows[0].reset_hint.as_deref(), Some("1h 13m"));
        assert_eq!(gemini.quota_windows[1].label, "7d");
        assert_eq!(gemini.quota_windows[1].used_percent, 82);

        let claude_3p = extract_vt_usage_and_limits_for_model(
            agy_modal,
            AgentKind::Agy,
            Some("claude-opus-5.5"),
        );
        assert_eq!(claude_3p.quota_windows.len(), 2);
        assert_eq!(claude_3p.quota_windows[0].label, "5h");
        assert_eq!(claude_3p.quota_windows[0].used_percent, 0);
        assert_eq!(claude_3p.quota_windows[1].label, "7d");
        assert_eq!(claude_3p.quota_windows[1].used_percent, 50);
    }

    #[test]
    fn parses_omp_and_pi_hints_without_false_positives() {
        assert_eq!(AgentKind::parse_hint("omp"), AgentKind::Omp);
        assert_eq!(AgentKind::parse_hint("/Users/zfu/.local/bin/omp"), AgentKind::Omp);
        assert_eq!(AgentKind::parse_hint("oh-my-pi"), AgentKind::Omp);
        assert_eq!(AgentKind::parse_hint("omp/19.4.7"), AgentKind::Omp);
        assert_eq!(AgentKind::parse_hint("pi"), AgentKind::Pi);
        assert_eq!(AgentKind::parse_hint("/opt/homebrew/bin/pi"), AgentKind::Pi);
        assert_eq!(AgentKind::parse_hint("pi-coding-agent"), AgentKind::Pi);
        assert_eq!(AgentKind::parse_hint("herdr:pi"), AgentKind::Pi);
        assert_eq!(AgentKind::parse_hint("π my-repo"), AgentKind::Pi);
        assert_eq!(AgentKind::parse_hint("hermes"), AgentKind::Hermes);
        assert_eq!(AgentKind::parse_hint("/Users/zfu/.local/bin/hermes"), AgentKind::Hermes);
        assert_eq!(AgentKind::parse_hint("hermes-agent"), AgentKind::Hermes);
        assert_eq!(AgentKind::parse_hint("herdr:hermes"), AgentKind::Hermes);
        assert_eq!(
            serde_json::to_string(&AgentKind::Hermes).unwrap(),
            "\"hermes\""
        );
        // Must NOT false-match common tools containing `pi` or `omp`
        assert_eq!(AgentKind::parse_hint("pip"), AgentKind::Unknown);
        assert_eq!(AgentKind::parse_hint("pip3 install"), AgentKind::Unknown);
        assert_eq!(AgentKind::parse_hint("copilot"), AgentKind::Unknown);
        assert_eq!(AgentKind::parse_hint("ping google.com"), AgentKind::Unknown);
        assert_eq!(AgentKind::parse_hint("compile"), AgentKind::Unknown);
        assert_eq!(AgentKind::parse_hint("composer"), AgentKind::Unknown);
        assert_eq!(AgentKind::parse_hint("docker-compose"), AgentKind::Unknown);
    }

    #[test]
    fn extracts_live_vt_model_thinking_level_and_mode_across_agents() {
        let pi_vt = "~/proj/retty (main)\n↑1.2k ↓420 $0.03   (anthropic) claude-sonnet-4-6 • high";
        let pi_u = extract_vt_usage_and_limits(pi_vt, AgentKind::Pi);
        assert_eq!(pi_u.model.as_deref(), Some("claude-sonnet-4-6"));
        assert_eq!(pi_u.thinking_level.as_deref(), Some("High"));

        let claude_vt = "❯ \n  Claude Opus 4.6 · high effort · plan mode · ctx 18%";
        let claude_u = extract_vt_usage_and_limits(claude_vt, AgentKind::Claude);
        assert_eq!(claude_u.model.as_deref(), Some("Claude Opus 4.6"));
        assert_eq!(claude_u.thinking_level.as_deref(), Some("High"));
        assert_eq!(claude_u.mode_label.as_deref(), Some("Plan"));

        let agy_vt = "Gemini 4 Neon (High) · ctx 23%";
        let agy_u = extract_vt_usage_and_limits(agy_vt, AgentKind::Agy);
        assert_eq!(agy_u.thinking_level.as_deref(), Some("High"));
    }

    #[test]
    fn detects_prompt_input_draft_and_ignores_placeholders() {
        assert_eq!(prompt_input_draft_text("❯ "), None);
        assert_eq!(prompt_input_draft_text("❯ Type a message or /help for commands"), None);
        assert_eq!(prompt_input_draft_text("│ ❯ Try \"fix typecheck errors\" │"), None);
        assert_eq!(
            prompt_input_draft_text("│ ❯ /usage │"),
            Some("/usage".to_string())
        );
        assert_eq!(
            prompt_input_draft_text("❯ /usage/usage"),
            Some("/usage/usage".to_string())
        );
        assert_eq!(
            prompt_input_draft_text("❯ fix the login bug"),
            Some("fix the login bug".to_string())
        );

        // agy 1.6.1 empty `>` composer with a past `> commit` turn right above must return None
        let agy_idle_screen = "\
> commit
● Ran (git commit)
  Committed cleanly.
────────────────────────────────────────────────────
>
────────────────────────────────────────────────────
? for shortcuts            auto · Gemini Neon · high";
        assert_eq!(prompt_input_draft_text(agy_idle_screen), None);

        let agy_typed_screen = "\
> commit
────────────────────────────────────────────────────
> check the logs
────────────────────────────────────────────────────
? for shortcuts            auto · Gemini Neon · high";
        assert_eq!(
            prompt_input_draft_text(agy_typed_screen),
            Some("check the logs".to_string())
        );

        // agy 1.6.1 idle mode placeholders (Auto / Accept-edits / Plan + wrapped 46-col narrow screen)
        for placeholder_line in [
            "> Auto mode: edits & safe commands auto-approved (shift+tab to cycle)",
            "> Accept-edits mode: file edits auto-approved (shift+tab to cycle)",
            "> Plan mode: research & plan only (shift+tab to cycle)",
        ] {
            let scr = format!(
                "────────────────────────────────────────────────────\n{placeholder_line}\n────────────────────────────────────────────────────\n? for shortcuts   auto · Orchestrator · Gemini Carbon"
            );
            assert_eq!(prompt_input_draft_text(&scr), None);
        }
        let wrapped_narrow = "\
──────────────────────────────────────────────
> Auto mode: edits & safe commands auto-approv
ed (shift+tab to cycle)
──────────────────────────────────────────────
? for shortcuts";
        assert_eq!(prompt_input_draft_text(wrapped_narrow), None);

        // agy 1.6.1 typing `/usage` while unfiltered `/` dropdown sits below bottom divider
        let agy_slash_dropdown = "\
────────────────────────────────────────────────────────────────────────────────
> /usage
────────────────────────────────────────────────────────────────────────────────
> /add-dir   Add a directory to the workspace
  /agents    Inspect subagents and list custom agents
  /artifact  View and review artifacts
  /btw       Ask a side question without interrupting the current task
  /changelog Show release notes and changes
  ↑/↓ Navigate · enter Select · tab Complete
esc to cancel                                Orchestrator · Gemini Carbon · high";
        assert_eq!(
            prompt_input_draft_text(agy_slash_dropdown),
            Some("/usage".to_string())
        );
    }

    #[test]
    fn parses_agy_1_6_models_and_quota_loading_and_loaded_screens() {
        let loading = "\
────────────────────────────────────────────────────────────────────────────────
>
────────────────────────────────────────────────────────────────────────────────
└ Models & Quota
  Account: fuzhuo233@gmail.com
  ⣷  Loading quota summary...
  ↑/↓ Scroll · pgup/pgdown Page · ctrl+end Bottom · ctrl+home Top · esc Close";
        assert!(looks_like_usage_overlay(loading, AgentKind::Agy));
        assert_eq!(prompt_input_draft_text(loading), None);

        let loaded = "\
      ▄▀▀▄        Antigravity CLI 1.6.1
     ▀▀▀▀▀▀       fuzhuo233@gmail.com (Google AI Ultra)
────────────────────────────────────────────────────────────────────────────────
>
────────────────────────────────────────────────────────────────────────────────
└ Models & Quota
────────────────────────────────────────────────────────────────────────────────
  Account: fuzhuo233@gmail.com
GEMINI MODELS
  Models within this group: Gemini Neon, Gemini Carbon, Gemini Helium, Gemini Hydrogen, Orchestrator
  Weekly Limit Remaining
    [████████████████████████████████████████░░░░░░░░░░] 79.64%
    Refreshes in 5d 19h 57m
  Five Hour Limit Remaining
    [█████████████████████████████████████████░░░░░░░░░] 81.88%
    Refreshes in 2h 35m
CLAUDE AND GPT MODELS
  Models within this group: Claude Opus 5.5, Claude Sonnet 5.5
  Weekly Limit Remaining
    [██████████████████████████████████████████████████] 100.00%
    Quota available
  (1–19 of 33 lines)
  ↑/↓ Scroll · pgup/pgdown Page · ctrl+end Bottom · ctrl+home Top · esc Close
                                                 Orchestrator · Gemini Carbon · high";
        assert!(looks_like_usage_overlay(loaded, AgentKind::Agy));
        assert_eq!(prompt_input_draft_text(loaded), None);

        let gemini = extract_vt_usage_and_limits_for_model(
            loaded,
            AgentKind::Agy,
            Some("Orchestrator (Neon)"),
        );
        assert_eq!(gemini.plan_label.as_deref(), Some("Ultra"));
        assert_eq!(gemini.quota_windows.len(), 2);
        assert_eq!(gemini.quota_windows[0].label, "5h");
        assert_eq!(gemini.quota_windows[0].used_percent, 18);
        assert_eq!(gemini.quota_windows[0].reset_hint.as_deref(), Some("2h 35m"));
        assert_eq!(gemini.quota_windows[1].label, "7d");
        assert_eq!(gemini.quota_windows[1].used_percent, 20);
        assert_eq!(
            gemini.quota_windows[1].reset_hint.as_deref(),
            Some("5d 19h 57m")
        );

        let claude = extract_vt_usage_and_limits_for_model(
            loaded,
            AgentKind::Agy,
            Some("Claude Opus 5.5"),
        );
        // Truncated 32-row screen only shows Claude's Weekly Limit; must NOT mix in Gemini's 5h!
        assert_eq!(claude.quota_windows.len(), 1);
        assert_eq!(claude.quota_windows[0].label, "7d");
        assert_eq!(claude.quota_windows[0].used_percent, 0);

        // Full 50-row agy 1.6.1 screen with PLAN + footer prose mentioning "5-hour limit"
        let full_50 = "\
└ Models & Quota
  Account: fuzhuo233@gmail.com
GEMINI MODELS
  Models within this group: Gemini Neon, Gemini Carbon, Gemini Helium, Gemini Hydrogen, Orchestrator (Neon)
  Weekly Limit Remaining
    [████████████████████████████████████████░░░░░░░░░░] 79.50%
    Refreshes in 5d 19h 46m
  Five Hour Limit Remaining
    [█████████████████████████████████████████░░░░░░░░░] 81.32%
    Refreshes in 2h 24m
CLAUDE AND GPT MODELS
  Models within this group: Claude Opus 5.5, Claude Sonnet 5.5
  Weekly Limit Remaining
    [██████████████████████████████████████████████████] 100.00%
    Quota available
  Five Hour Limit Remaining
    [██████████████████████████████████████████████████] 100.00%
    Quota available
PLAN  Google AI Ultra
  │Within each group, models share a weekly limit and a 5-hour limit. Quota is
  │The 5-hour limit smooths out aggregate demand.
  ↑/↓ Scroll · esc Close";
        let g50 = extract_vt_usage_and_limits_for_model(
            full_50,
            AgentKind::Agy,
            Some("Orchestrator (Neon)"),
        );
        assert_eq!(g50.plan_label.as_deref(), Some("Ultra"));
        assert_eq!(g50.quota_windows.len(), 2);
        assert_eq!(g50.quota_windows[0].label, "5h");
        assert_eq!(g50.quota_windows[0].used_percent, 19);
        assert_eq!(g50.quota_windows[0].reset_hint.as_deref(), Some("2h 24m"));
        assert_eq!(g50.quota_windows[1].label, "7d");
        assert_eq!(g50.quota_windows[1].used_percent, 20);
        assert_eq!(g50.quota_windows[1].reset_hint.as_deref(), Some("5d 19h 46m"));

        let c50 = extract_vt_usage_and_limits_for_model(
            full_50,
            AgentKind::Agy,
            Some("gpt-5.2"),
        );
        assert_eq!(c50.plan_label.as_deref(), Some("Ultra"));
        assert_eq!(c50.quota_windows.len(), 2);
        assert_eq!(c50.quota_windows[0].used_percent, 0);
        assert_eq!(c50.quota_windows[1].used_percent, 0);

        // If scrolled so only CLAUDE AND GPT MODELS is visible, Gemini must NOT adopt Claude's 0%
        let claude_only_scroll = "\
CLAUDE AND GPT MODELS
  Models within this group: Claude Opus 5.5, Claude Sonnet 5.5
  Weekly Limit Remaining
    [██████████████████████████████████████████████████] 100.00%
    Quota available
  Five Hour Limit Remaining
    [██████████████████████████████████████████████████] 100.00%
    Quota available";
        let g_scrolled = extract_vt_usage_and_limits_for_model(
            claude_only_scroll,
            AgentKind::Agy,
            Some("Gemini Neon (High)"),
        );
        assert!(g_scrolled.quota_windows.is_empty());

        // Idle chat screen whose conversation prose mentions quota terms must NOT be treated as an open overlay
        let idle_chat_prose = "\
  实抓了 agy 1.6.1 完整 50 行 /usage 面板（含 GEMINI MODELS、CLAUDE AND GPT MODELS、PLAN Google AI Ultra）
  - Five Hour Limit Remaining / Weekly Limit Remaining / Refreshes in 2h 24m
  - Models & Quota 加载态提示 Loading quota summary...
────────────────────────────────────────────────────────────────────────────────
> Auto mode: edits & safe commands auto-approved (shift+tab to cycle)
────────────────────────────────────────────────────────────────────────────────
? for shortcuts                                  auto · Orchestrator · Gemini Carbon · high";
        assert!(!looks_like_usage_overlay(idle_chat_prose, AgentKind::Agy));
        assert_eq!(prompt_input_draft_text(idle_chat_prose), None);

        // Rewind Conversation screen (double-Esc) must never be treated as a usage overlay
        let rewind_screen = "\
────────────────────────────────────────────────────────────────────────────────
>
────────────────────────────────────────────────────────────────────────────────
Rewind Conversation (chat only)
Workspace and artifact files are left untouched.
  另外目前的 /usage 显示status 至少对于 agy还是不work的
> (current)
  [153–162 of 162 items]
Keyboard: ↑/↓ Navigate  enter Select  esc Cancel";
        assert!(!looks_like_usage_overlay(rewind_screen, AgentKind::Agy));

        // Chat prose above `└ Models & Quota` mentioning fake percentages must NOT pollute overlay values
        let prose_plus_overlay = "\
  Previous reply: Gemini Models Five Hour Limit Remaining 1% and Weekly Limit Remaining 2%
  fuzhuo233@gmail.com (Google AI Ultra)
────────────────────────────────────────────────────────────────────────────────
>
────────────────────────────────────────────────────────────────────────────────
└ Models & Quota
  Account: fuzhuo233@gmail.com
GEMINI MODELS
  Weekly Limit Remaining
    [████████████████████████████████████████░░░░░░░░░░] 79.50%
    Refreshes in 5d 19h 46m
  Five Hour Limit Remaining
    [█████████████████████████████████████████░░░░░░░░░] 81.32%
    Refreshes in 2h 24m
  ↑/↓ Scroll · esc Close";
        assert!(looks_like_usage_overlay(prose_plus_overlay, AgentKind::Agy));
        let clean = extract_vt_usage_and_limits_for_model(
            prose_plus_overlay,
            AgentKind::Agy,
            Some("Orchestrator (Neon)"),
        );
        assert_eq!(clean.plan_label.as_deref(), Some("Ultra"));
        assert_eq!(clean.quota_windows.len(), 2);
        assert_eq!(clean.quota_windows[0].label, "5h");
        assert_eq!(clean.quota_windows[0].used_percent, 19);
        assert_eq!(clean.quota_windows[1].label, "7d");
        assert_eq!(clean.quota_windows[1].used_percent, 20);

        assert_eq!(format_compact_reset_hint("5d 19h 46m"), "5d19h");
        assert_eq!(format_compact_reset_hint("2h 24m"), "2h24m");
        assert_eq!(format_compact_reset_hint("0d 45m"), "45m");
        assert_eq!(format_compact_reset_hint("8:59pm"), "8:59pm");
        assert_eq!(format_compact_reset_hint("Dec 24"), "Dec 24");
    }

    #[test]
    fn parses_agy_1_6_inline_refreshes_and_decimal_percentages() {
        let agy_16 = "\
╭─ Usage ──────────────────────────────────────────╮
│ Gemini Models                                    │
│   Five Hour Limit Remaining                      │
│   ██████████████████░░  89.00%  Refreshes in 2h 55m │
│   Weekly Limit Remaining                         │
│   ██████████████████░░  90.5%   Refreshes in 6d 10h │
│ MODEL CREDITS                                    │
│ esc to dismiss                                   │
╰──────────────────────────────────────────────────╯";
        assert!(looks_like_usage_overlay(agy_16, AgentKind::Agy));
        let u = extract_vt_usage_and_limits_for_model(
            agy_16,
            AgentKind::Agy,
            Some("Gemini Neon (High)"),
        );
        assert_eq!(u.quota_windows.len(), 2);
        assert_eq!(u.quota_windows[0].label, "5h");
        assert_eq!(u.quota_windows[0].used_percent, 11);
        assert_eq!(u.quota_windows[0].reset_hint.as_deref(), Some("2h 55m"));
        assert_eq!(u.quota_windows[1].label, "7d");
        assert_eq!(u.quota_windows[1].used_percent, 9);
        assert_eq!(u.quota_windows[1].reset_hint.as_deref(), Some("6d 10h"));
    }

    #[test]
    fn parses_agy_1_6_4_narrow_right_clipped_decimal_bars() {
        // Real `agy 1.6.4` `/usage` at 62x36 cols: `%` (and trailing `0%` on `100.00%`) is clipped!
        let agy_62x36 = "\
└ Models & Quota
  Account: fuzhuo233@gmail.com
GEMINI MODELS
  Models within this group: Gemini Neon, Gemini Carbon, Gemini
  Helium, Gemini Hydrogen, Orchestrator (Neon), Orchestrator
  (Carbon)
  Weekly Limit Remaining
[█████████████████████████████████████████████████░] 98.17
  Refreshes in 6d 23h 16m
  Five Hour Limit Remaining
[██████████████████████████████████████████████░░░░] 92.67
  Refreshes in 4h 38m
CLAUDE AND GPT MODELS
  Models within this group: Claude Opus 5.5, Claude Sonnet 5.5
  Weekly Limit Remaining
[██████████████████████████████████████████████████] 100.0
  Quota available
  Five Hour Limit Remaining
  (1–22 of 33 lines)
  ↑/↓ Scroll · pgup/pgdown Page · ctrl+end Bottom
  ctrl+home Top · esc Close";
        assert!(looks_like_usage_overlay(agy_62x36, AgentKind::Agy));
        let g = extract_vt_usage_and_limits_for_model(
            agy_62x36,
            AgentKind::Agy,
            Some("Gemini Neon (XHigh)"),
        );
        assert_eq!(g.quota_windows.len(), 2);
        assert_eq!(g.quota_windows[0].label, "5h");
        assert_eq!(g.quota_windows[0].used_percent, 7);
        assert_eq!(g.quota_windows[0].reset_hint.as_deref(), Some("4h 38m"));
        assert_eq!(g.quota_windows[1].label, "7d");
        assert_eq!(g.quota_windows[1].used_percent, 2);
        assert_eq!(g.quota_windows[1].reset_hint.as_deref(), Some("6d 23h 16m"));

        let c = extract_vt_usage_and_limits_for_model(
            agy_62x36,
            AgentKind::Agy,
            Some("Claude Opus 5.5"),
        );
        assert_eq!(c.quota_windows.len(), 1);
        assert_eq!(c.quota_windows[0].label, "7d");
        assert_eq!(c.quota_windows[0].used_percent, 0);

        // Real `agy 1.6.4` at 38x24 cols (iPhone portrait): `98.17%` clipped to `98.`!
        let agy_38x24 = "\
└ Models & Quota
  Account: fuzhuo233@gmail.com
GEMINI MODELS
  Models within this group: Gemini Neo
  Weekly Limit Remaining
[███████████████████████████░] 98.
  Refreshes in 6d 23h 16m
  (1–9 of 39 lines)
  ↑/↓ Scroll · pgup/pgdown Page
  esc Close";
        let g38 = extract_vt_usage_and_limits_for_model(
            agy_38x24,
            AgentKind::Agy,
            Some("Gemini Neon"),
        );
        assert_eq!(g38.quota_windows.len(), 1);
        assert_eq!(g38.quota_windows[0].label, "7d");
        assert_eq!(g38.quota_windows[0].used_percent, 2);
        assert_eq!(g38.quota_windows[0].reset_hint.as_deref(), Some("6d 23h 16m"));

        // Scrolled `agy 1.6.4` PageDown frame at 62x24 where Gemini's 5h header scrolled off top:
        // Gemini picks up orphaned 5h bar, while Claude must NOT mistake it for Claude's 5h!
        let agy_scrolled_62x24 = "\
└ Models & Quota
[██████████████████████████████████████████████░░░░] 92.27
  Refreshes in 4h 35m
CLAUDE AND GPT MODELS
  Weekly Limit Remaining
[██████████████████████████████████████████████████] 100.0
  Quota available
  (11–20 of 36 lines)
  esc Close";
        let g_sc = extract_vt_usage_and_limits_for_model(
            agy_scrolled_62x24,
            AgentKind::Agy,
            Some("Gemini Neon"),
        );
        assert_eq!(g_sc.quota_windows.len(), 1);
        assert_eq!(g_sc.quota_windows[0].label, "5h");
        assert_eq!(g_sc.quota_windows[0].used_percent, 8);
        assert_eq!(g_sc.quota_windows[0].reset_hint.as_deref(), Some("4h 35m"));

        let c_sc = extract_vt_usage_and_limits_for_model(
            agy_scrolled_62x24,
            AgentKind::Agy,
            Some("Claude Opus 5.5"),
        );
        assert_eq!(c_sc.quota_windows.len(), 1);
        assert_eq!(c_sc.quota_windows[0].label, "7d");
        assert_eq!(c_sc.quota_windows[0].used_percent, 0);

        // Severely clipped single digit (`98.17%` -> `9`) must fall back to bar ratio (~96% rem -> 4% used)
        assert_eq!(
            find_bar_clipped_percent_value("[███████████████████████████░] 9"),
            Some(96)
        );
    }

    #[test]
    fn detect_pane_agent_rejects_dead_owner_status_and_non_agent_foreground() {
        use crate::rex::protocol::{ProgramStatus, ProgramStatusOwner};

        let dead_owner_status = ProgramStatus {
            state: "idle".into(),
            app: Some("antigravity".into()),
            effective_app: Some("antigravity".into()),
            owner: Some(ProgramStatusOwner {
                pid: 87677,
                name: "agy".into(),
            }),
            ..Default::default()
        };

        // Exited back to zsh with stale agy status + title
        let zsh_after_agy = BlockMeta {
            process: Some("zsh".into()),
            foreground_pid: Some(59774),
            ancestor_pids: vec![59773],
            ancestor_names: vec!["login".into()],
            title: "Antigravity".into(),
            statuses: vec![dead_owner_status.clone()],
            ..Default::default()
        };
        assert_eq!(detect_pane_agent(Some(&zsh_after_agy)), AgentKind::Unknown);

        // User then launched vim or ssh in that same pane: dead agy status + stale title must NOT match!
        let vim_after_agy = BlockMeta {
            process: Some("nvim".into()),
            foreground_pid: Some(60100),
            ancestor_pids: vec![59774, 59773],
            ancestor_names: vec!["zsh".into(), "login".into()],
            title: "Antigravity".into(),
            statuses: vec![dead_owner_status.clone()],
            ..Default::default()
        };
        assert_eq!(detect_pane_agent(Some(&vim_after_agy)), AgentKind::Unknown);

        // Even an orphaned "working" record with a dead owner PID must not trigger when foreground is ssh
        let orphaned_working = BlockMeta {
            process: Some("ssh".into()),
            foreground_pid: Some(60200),
            ancestor_pids: vec![59774],
            ancestor_names: vec!["zsh".into()],
            statuses: vec![ProgramStatus {
                state: "working".into(),
                app: Some("antigravity".into()),
                owner: Some(ProgramStatusOwner {
                    pid: 87677,
                    name: "agy".into(),
                }),
                ..Default::default()
            }],
            ..Default::default()
        };
        assert_eq!(detect_pane_agent(Some(&orphaned_working)), AgentKind::Unknown);

        // Live agy running a child git/zsh tool (agy pid 41121 is in ancestor_pids) MUST still detect Agy!
        let agy_running_child = BlockMeta {
            process: Some("git".into()),
            foreground_pid: Some(41200),
            ancestor_pids: vec![41121, 43630],
            ancestor_names: vec!["agy".into(), "zsh".into()],
            statuses: vec![ProgramStatus {
                state: "working".into(),
                app: Some("antigravity".into()),
                owner: Some(ProgramStatusOwner {
                    pid: 41121,
                    name: "agy".into(),
                }),
                ..Default::default()
            }],
            ..Default::default()
        };
        assert_eq!(detect_pane_agent(Some(&agy_running_child)), AgentKind::Agy);
    }

    #[test]
    fn detect_agent_from_screen_prefers_agy_footer_over_hermes_paths_in_body() {
        let agy_screen = "\
● Ran (python3 -c 'p = os.path.expanduser(\"~/.hermes/state.db\")')\n\
HERMES ROW: ('20261213_170856_a779c8', 'Capture Retty Windows on PS5')\n\
────────────────────────────────────────────────────────────\n\
>\n\
────────────────────────────────────────────────────────────\n\
esc to cancel                           auto · Orchestrator · Gemini Neon · xhigh\n";
        assert_eq!(detect_agent_from_screen(agy_screen), AgentKind::Agy);

        let hermes_screen = "\
Nous Research · Hermes Agent\n\
> /reasoning high\n";
        assert_eq!(detect_agent_from_screen(hermes_screen), AgentKind::Hermes);
    }

    #[test]
    fn classifies_fresh_claude_screens_and_filters_recent_activity_fingerprints() {
        let boxed_welcome = "\
╭─── Claude Code v2.1.337 ─────────────────────────────────────────╮\n\
│  Welcome back zfu!       Tips for getting started                │\n\
│      ▐▛███▜▌             Run /init to create a CLAUDE.md         │\n\
│     ▝▜█████▛▘            ──────────────────────────────────────  │\n\
│       ▘▘ ▝▝              Recent activity                         │\n\
│  Opus 4.6 · Claude Max   Fix macOS scroll-up auto-follow bug     │\n\
│  ~/proj/retty            Add Hermes agent chat support           │\n\
│                          /resume for more                        │\n\
╰──────────────────────────────────────────────────────────────────╯\n\
────────────────────────────────────────────────────────────────────\n\
❯ Try \"how does agent_chat.rs work?\"\n\
────────────────────────────────────────────────────────────────────\n\
  ? for shortcuts\n";
        assert_eq!(
            classify_live_agent_screen(boxed_welcome, AgentKind::Claude),
            LiveScreenSessionState::FreshEmpty
        );
        assert!(
            extract_screen_fingerprints(boxed_welcome).is_empty(),
            "Recent activity titles inside welcome box must NEVER become fingerprints"
        );

        let unboxed_welcome = "\
zfu@mac ~/proj/retty (main) -> git status\n\
On branch main — nothing to commit, working tree clean\n\
zfu@mac ~/proj/retty (main) -> claude\n\
 ▐▛███▜▌   Claude Code v2.1.337\n\
▝▜█████▛▘  Opus 4.6 · Claude Max\n\
  ▘▘ ▝▝    ~/proj/retty\n\
────────────────────────────────────────────────────────────────────\n\
❯\n\
────────────────────────────────────────────────────────────────────\n\
  ? for shortcuts\n";
        assert_eq!(
            classify_live_agent_screen(unboxed_welcome, AgentKind::Claude),
            LiveScreenSessionState::FreshEmpty
        );
        assert!(extract_screen_fingerprints(unboxed_welcome).is_empty());

        let cleared = "\
❯ /clear\n\
  ⎿  (no content)\n\
────────────────────────────────────────────────────────────────────\n\
❯\n\
────────────────────────────────────────────────────────────────────\n\
  ? for shortcuts\n";
        assert_eq!(
            classify_live_agent_screen(cleared, AgentKind::Claude),
            LiveScreenSessionState::FreshEmpty
        );

        let trust_prompt = "\
Do you trust the files in this folder?\n\
  /Users/zfu/proj/new-repo\n\
❯ 1. Yes, proceed\n\
  2. No, exit\n";
        assert_eq!(
            classify_live_agent_screen(trust_prompt, AgentKind::Claude),
            LiveScreenSessionState::FreshEmpty
        );

        let first_turn = "\
 ▐▛███▜▌   Claude Code v2.1.337\n\
▝▜█████▛▘  Opus 4.6 · Claude Max\n\
  ▘▘ ▝▝    ~/proj/retty\n\
\n\
❯ fix sidebar width\n\
────────────────────────────────────────────────────────────────────\n\
❯\n\
────────────────────────────────────────────────────────────────────\n\
  ? for shortcuts\n";
        assert_eq!(
            classify_live_agent_screen(first_turn, AgentKind::Claude),
            LiveScreenSessionState::StartupWithContent
        );
        let fps = extract_screen_fingerprints(first_turn);
        assert!(
            fps.iter().any(|f| f.contains("fix sidebar width")),
            "expected short first prompt in fingerprints, got: {fps:?}"
        );

        let ongoing = "\
● I updated render_tasks_card and render_queued_messages_card to align with 760px.\n\
  All 113 retty-core tests passed cleanly on macOS arm64.\n\
────────────────────────────────────────────────────────────────────\n\
❯\n\
────────────────────────────────────────────────────────────────────\n\
  ? for shortcuts\n";
        assert_eq!(
            classify_live_agent_screen(ongoing, AgentKind::Claude),
            LiveScreenSessionState::Ongoing
        );
    }

    #[test]
    fn select_best_session_candidate_enforces_exact_pid_and_prevents_fresh_cross_binding() {
        let old_same_cwd = AgentSessionCandidate {
            id: "old-session".into(),
            agent: AgentKind::Claude,
            path: "/tmp/old-session.jsonl".into(),
            title: "Old chat".into(),
            cwd: Some("/Users/zfu/proj/retty".into()),
            modified_ms: 2000,
            file_bytes: 5000,
            cwd_match: true,
            fingerprint_hits: 0,
            exact_match: false,
        };
        let new_matched = AgentSessionCandidate {
            id: "new-session".into(),
            agent: AgentKind::Claude,
            path: "/tmp/new-session.jsonl".into(),
            title: "New chat".into(),
            cwd: Some("/Users/zfu/proj/retty".into()),
            modified_ms: 1500,
            file_bytes: 500,
            cwd_match: true,
            fingerprint_hits: 2,
            exact_match: true,
        };
        let unknown_cwd_other = AgentSessionCandidate {
            id: "mystery".into(),
            agent: AgentKind::Claude,
            path: "/tmp/mystery.jsonl".into(),
            title: "Other project".into(),
            cwd: None,
            modified_ms: 9999,
            file_bytes: 1000,
            cwd_match: false,
            fingerprint_hits: 0,
            exact_match: false,
        };

        let only_old = [old_same_cwd.clone()];
        let both = [old_same_cwd.clone(), new_matched.clone()];

        assert!(select_best_session_candidate(
            &only_old,
            AgentKind::Claude,
            Some("/Users/zfu/proj/retty"),
            None,
            Some("brand-new-uuid-not-on-disk"),
            LiveScreenSessionState::Ongoing,
        )
        .is_none());

        let picked = select_best_session_candidate(
            &both,
            AgentKind::Claude,
            Some("/Users/zfu/proj/retty"),
            None,
            Some("new-session"),
            LiveScreenSessionState::Ongoing,
        )
        .expect("should pick exact PID session");
        assert_eq!(picked.id, "new-session");

        assert!(select_best_session_candidate(
            &only_old,
            AgentKind::Claude,
            Some("/Users/zfu/proj/retty"),
            None,
            None,
            LiveScreenSessionState::FreshEmpty,
        )
        .is_none());

        let manual = select_best_session_candidate(
            &only_old,
            AgentKind::Claude,
            Some("/Users/zfu/proj/retty"),
            Some("old-session"),
            Some("brand-new-uuid"),
            LiveScreenSessionState::FreshEmpty,
        )
        .expect("manual selection should always resolve");
        assert_eq!(manual.id, "old-session");

        assert!(select_best_session_candidate(
            &only_old,
            AgentKind::Claude,
            Some("/Users/zfu/proj/retty"),
            None,
            None,
            LiveScreenSessionState::StartupWithContent,
        )
        .is_none());
        let fp_hit = select_best_session_candidate(
            &both,
            AgentKind::Claude,
            Some("/Users/zfu/proj/retty"),
            None,
            None,
            LiveScreenSessionState::StartupWithContent,
        )
        .expect("should pick fingerprint-matched candidate");
        assert_eq!(fp_hit.id, "new-session");

        assert!(select_best_session_candidate(
            &[unknown_cwd_other],
            AgentKind::Claude,
            Some("/Users/zfu/proj/new-dir"),
            None,
            None,
            LiveScreenSessionState::Ongoing,
        )
        .is_none());
    }

    #[test]
    fn classifies_fresh_screens_for_pi_codex_opencode_and_hermes() {
        let fresh_pi = "\
▀▀█ v1.5.2
█▀ █ esc interrupt · ctrl+c/ctrl+d clear/exit · / commands · ! bash · ctrl+o more
Press ctrl+o to show full startup help and loaded resources.

Pi can explain its own features and look up its docs. Ask it how to use or extend Pi.
────────────────────────────────────────────────────────────────────────
────────────────────────────────────────────────────────────────────────
~/proj/retty (main)     0.0%/200k (auto)   claude-sonnet-4-6
";
        assert_eq!(
            classify_live_agent_screen(fresh_pi, AgentKind::Pi),
            LiveScreenSessionState::FreshEmpty
        );
        assert!(extract_screen_fingerprints(fresh_pi).is_empty());

        let ongoing_pi = "\
Can you inspect the SQLite query timeout in remote.rs?
I checked remote.rs and found the read-only timeout is set to 2.0 seconds.
────────────────────────────────────────────────────────────────────────
────────────────────────────────────────────────────────────────────────
~/proj/retty (main)     12.4%/200k (auto)   claude-sonnet-4-6
";
        assert_eq!(
            classify_live_agent_screen(ongoing_pi, AgentKind::Pi),
            LiveScreenSessionState::Ongoing
        );

        let fresh_codex = "\
OpenAI Codex v0.149.0
model: gpt-5-codex high   /model to change
directory: ~/proj/retty
────────────────────────────────────────────────────────────────────────
› Ask Codex to do anything
────────────────────────────────────────────────────────────────────────
";
        assert_eq!(
            classify_live_agent_screen(fresh_codex, AgentKind::Codex),
            LiveScreenSessionState::FreshEmpty
        );
        assert!(extract_screen_fingerprints(fresh_codex).is_empty());

        let fresh_opencode = "\
█▀▀█ █▀▀█ █▀▀█ █▀▀▄ █▀▀█ █▀▀█ █▀▀▄ █▀▀█
█  █ █  █ █▀▀▀ █  █ █    █  █ █  █ █▀▀▀
▀▀▀▀ █▀▀▀ ▀▀▀▀ ▀  ▀ ▀▀▀▀ ▀▀▀▀ ▀▀▀  ▀▀▀▀
┃ Ask anything, / for commands, @ for context
  tab agents   ctrl+p commands
~/proj/retty   2.5.1
";
        assert_eq!(
            classify_live_agent_screen(fresh_opencode, AgentKind::OpenCode),
            LiveScreenSessionState::FreshEmpty
        );
        assert!(extract_screen_fingerprints(fresh_opencode).is_empty());

        let ongoing_opencode = "\
How does tailscale failover choose the backup host?
The host monitor promotes the first reachable backup endpoint after 2 failed probes.
┃ Ask anything, / for commands, @ for context
  tab agents   ctrl+p commands
";
        assert_eq!(
            classify_live_agent_screen(ongoing_opencode, AgentKind::OpenCode),
            LiveScreenSessionState::Ongoing
        );

        let fresh_hermes = "\
╭──────────── Hermes Agent ────────────╮
│  Model: claude-sonnet-4-6            │
│  42 tools · 18 skills · /help for commands │
╰──────────────────────────────────────╯
Welcome to Hermes Agent! Type your message or /help for commands.
❯
";
        assert_eq!(
            classify_live_agent_screen(fresh_hermes, AgentKind::Hermes),
            LiveScreenSessionState::FreshEmpty
        );
        assert!(extract_screen_fingerprints(fresh_hermes).is_empty());

        let hermes_first_turn = "\
╭──────────── Hermes Agent ────────────╮
│  Model: claude-sonnet-4-6            │
│  42 tools · 18 skills · /help for commands │
╰──────────────────────────────────────╯
Welcome to Hermes Agent! Type your message or /help for commands.
❯ fix the auth bug
";
        assert_eq!(
            classify_live_agent_screen(hermes_first_turn, AgentKind::Hermes),
            LiveScreenSessionState::StartupWithContent
        );
        let fps = extract_screen_fingerprints(hermes_first_turn);
        assert!(
            fps.iter().any(|fp| fp.contains("fix the auth bug")),
            "expected Hermes first turn fingerprint, got {fps:?}"
        );
    }

    #[test]
    fn strip_prompt_prefix_and_screen_analysis_handle_multibyte_cjk_safely() {
        assert_eq!(strip_prompt_prefix("发布更新吧，目前似乎每天有太多的更新"), None);
        assert_eq!(strip_prompt_prefix("双端均已完成部署并启动"), None);
        assert_eq!(strip_prompt_prefix("🚀🎉✨🔥💻"), None);
        assert_eq!(strip_prompt_prefix("HERMES>"), Some(""));
        assert_eq!(strip_prompt_prefix("hermes> 中文测试"), Some(" 中文测试"));

        let cjk_screen = "\
发布更新吧，目前似乎每天有太多的更新，并且还没有到一个稳定版本
双端均已完成部署并启动：
- zfu-iPhone（iOS）：已完成重编并启动
- ssh mini（macOS 桌面端）：已完成 release 编译并启动
────────────────────────────────────────────────────────────────────────
❯
────────────────────────────────────────────────────────────────────────
";
        assert_eq!(
            classify_live_agent_screen(cjk_screen, AgentKind::Agy),
            LiveScreenSessionState::Ongoing
        );
        let fps = extract_screen_fingerprints(cjk_screen);
        assert!(
            fps.iter().any(|fp| fp.contains("发布更新吧")),
            "expected CJK screen fingerprint, got {fps:?}"
        );
    }

    #[test]
    fn ongoing_conversation_mentioning_banner_phrases_stays_ongoing() {
        let ongoing_with_banner_mentions = "\
❯ Summarize why Windows session binding failed in v0.1.28
● We found that exec_host_shell overflowed Windows CreateProcessW when running DISCOVER_SESSIONS_SH.
● Mentions of Welcome back or Claude Code v2.1.114 inside an ongoing reply must not reset state.
● Same for Antigravity CLI v0.1.28, Hermes Agent, and even quoting \"do you trust the files in this folder\".
────────────────────────────────────────────────────────────────────────
❯
────────────────────────────────────────────────────────────────────────
";
        assert_eq!(
            classify_live_agent_screen(ongoing_with_banner_mentions, AgentKind::Claude),
            LiveScreenSessionState::Ongoing
        );
        let fps = extract_screen_fingerprints(ongoing_with_banner_mentions);
        assert!(
            fps.iter().any(|fp| fp.contains("Windows CreateProcessW")),
            "expected full ongoing fingerprints to be preserved, got {fps:?}"
        );

        let ongoing_ending_with_banner_phrase = "\
❯ Check the latest release notes and agent status
● Release notes mention Claude Code v2.1.114 and Antigravity CLI v0.1.28
● Welcome back
────────────────────────────────────────────────────────────────────────
❯
────────────────────────────────────────────────────────────────────────
";
        assert_eq!(
            classify_live_agent_screen(ongoing_ending_with_banner_phrase, AgentKind::Agy),
            LiveScreenSessionState::Ongoing
        );

        let ongoing_plain_prose = "\
How does session binding work across OpenCode and Hermes Agent?
The discovery script extracts SQLite message tails and matches live fingerprints.
Welcome back to the thread once Hermes Agent finishes syncing.
┃ Ask anything, / for commands, @ for context
  tab agents   ctrl+p commands
";
        assert_eq!(
            classify_live_agent_screen(ongoing_plain_prose, AgentKind::OpenCode),
            LiveScreenSessionState::Ongoing
        );
    }

    #[test]
    fn ongoing_selection_prefers_fingerprint_hits_and_handles_cwd_mismatch() {
        let mk = |id: &str, cwd: Option<&str>, cwd_match: bool, hits: u32| AgentSessionCandidate {
            id: id.into(),
            agent: AgentKind::Claude,
            path: format!("/tmp/{id}.jsonl"),
            title: id.into(),
            cwd: cwd.map(String::from),
            modified_ms: 1000,
            file_bytes: 1024,
            cwd_match,
            fingerprint_hits: hits,
            exact_match: false,
        };

        // Prefer cwd_match + fingerprint_hits > 0 over an earlier cwd_match with 0 hits
        let cands = vec![
            mk("stale-same-cwd", Some("/repo"), true, 0),
            mk("active-same-cwd", Some("/repo"), true, 1),
        ];
        let picked = select_best_session_candidate(
            &cands,
            AgentKind::Claude,
            Some("/repo"),
            None,
            None,
            LiveScreenSessionState::Ongoing,
        );
        assert_eq!(picked.map(|c| c.id.as_str()), Some("active-same-cwd"));

        // Strong fingerprint proof (>= 2 hits) still binds even when cwd formatting/symlink differs
        let mismatch_cands = vec![
            mk("wrong-0-hits", Some("/other-a"), false, 0),
            mk("matched-symlink-cwd", Some("/private/repo"), false, 2),
        ];
        let picked_mismatch = select_best_session_candidate(
            &mismatch_cands,
            AgentKind::Claude,
            Some("/repo"),
            None,
            None,
            LiveScreenSessionState::Ongoing,
        );
        assert_eq!(
            picked_mismatch.map(|c| c.id.as_str()),
            Some("matched-symlink-cwd")
        );
    }

    #[test]
    fn agy_ignores_chat_prose_quotas_and_parses_wrapped_7d_refresh() {
        let prose_only = "\
❯ Check why 5h 6% 3h13m · 7d 26% is missing the weekly reset time
● Looking into quota_cache.json where 7d 26% had no reset hint.
                                                 Gemini Neon · XHigh";
        let from_prose = extract_vt_usage_and_limits_for_model(
            prose_only,
            AgentKind::Agy,
            Some("Gemini Neon (XHigh)"),
        );
        assert!(
            from_prose.quota_windows.is_empty(),
            "agy chat prose outside /usage overlay must not scrape quota_windows: {:?}",
            from_prose.quota_windows
        );

        let wrapped_overlay = "\
────────────────────────────────────────────────────────────────────────────────
└ Models & Quota
────────────────────────────────────────────────────────────────────────────────
GEMINI MODELS
  Weekly Limit Remaining
    [█████████████████████████████████████░░░░░░░░░░░░░] 74.00%  Refreshes
    in 5d 19h 57m
  Five Hour Limit Remaining
    [███████████████████████████████████████████████░░░] 94.00%
    • Refreshes in 3h 13m
  ↑/↓ Scroll · esc Close";
        let parsed = extract_vt_usage_and_limits_for_model(
            wrapped_overlay,
            AgentKind::Agy,
            Some("Gemini Neon (XHigh)"),
        );
        assert_eq!(parsed.quota_windows.len(), 2);
        assert_eq!(parsed.quota_windows[0].label, "5h");
        assert_eq!(parsed.quota_windows[0].used_percent, 6);
        assert_eq!(parsed.quota_windows[0].reset_hint.as_deref(), Some("3h 13m"));
        assert_eq!(parsed.quota_windows[1].label, "7d");
        assert_eq!(parsed.quota_windows[1].used_percent, 26);
        assert_eq!(
            parsed.quota_windows[1].reset_hint.as_deref(),
            Some("5d 19h 57m")
        );
    }

    #[test]
    fn select_best_session_candidate_refuses_blind_cross_workspace_guess_without_cwd_or_fingerprints() {
        let ros_other = AgentSessionCandidate {
            id: "508b403a-acc6-414c-953f-33e75af2bff3".into(),
            agent: AgentKind::Agy,
            path: "/Users/zfu/.gemini/antigravity-cli/brain/508b403a/transcript.jsonl".into(),
            title: "Debugging Tailscale Auth Log in Mihomo Container".into(),
            cwd: Some("/Users/zfu/Downloads/ros".into()),
            modified_ms: 9999,
            file_bytes: 1_500_000,
            cwd_match: false,
            fingerprint_hits: 0,
            exact_match: false,
        };
        let retty_fp = AgentSessionCandidate {
            id: "6ddbb913-4ef3-49b3-b64a-2871bab7070a".into(),
            agent: AgentKind::Agy,
            path: "/Users/zfu/.gemini/antigravity-cli/brain/6ddbb913/transcript.jsonl".into(),
            title: "Evaluating ACP Protocol UI Integration".into(),
            cwd: Some("/Users/zfu/proj/android_proj/retty".into()),
            modified_ms: 8888,
            file_bytes: 18_800_000,
            cwd_match: false,
            fingerprint_hits: 2,
            exact_match: false,
        };

        // Without CWD, PID, or fingerprint overlap, NEVER blindly bind to another workspace!
        assert!(
            select_best_session_candidate(
                &[ros_other.clone()],
                AgentKind::Agy,
                None,
                None,
                None,
                LiveScreenSessionState::Ongoing,
            )
            .is_none(),
            "must not blindly bind across workspaces when cwd, exact pid, and fingerprints are all missing"
        );

        // Once live terminal screen fingerprints match, binding succeeds even without CWD.
        let cands = [ros_other, retty_fp];
        let picked = select_best_session_candidate(
            &cands,
            AgentKind::Agy,
            None,
            None,
            None,
            LiveScreenSessionState::Ongoing,
        )
        .expect("should bind when live screen fingerprints match");
        assert_eq!(picked.id, "6ddbb913-4ef3-49b3-b64a-2871bab7070a");
    }

    #[test]
    fn snapshot_matches_screen_fingerprints_and_verification_rebind_rules() {
        let ros_snap = AgentConversationSnapshot {
            session_id: "508b403a".into(),
            session_path: "/tmp/508b403a.jsonl".into(),
            agent: AgentKind::Agy,
            driver: AgentChatDriverKind::TranscriptPty,
            title: "Debugging Tailscale Auth Log in Mihomo Container".into(),
            model: None,
            cwd: Some("/Users/zfu/Downloads/ros".into()),
            file_bytes: 1000,
            total_steps: 1,
            turns: vec![AgentTurn {
                id: "t1".into(),
                user_text: "check mihomo-speed and meowby routing".into(),
                user_images: Vec::new(),
                started_at_ms: None,
                finished_at_ms: None,
                duration_secs: None,
                work_summary: None,
                timeline: Vec::new(),
                final_response: Some("Tailscale auth log shows container bridge ok.".into()),
                in_progress: false,
            }],
            available_sessions: Vec::new(),
            live_tail_lines: Vec::new(),
            tasks: Vec::new(),
            usage: None,
            vt_screen_lines: Vec::new(),
            pending_approval: None,
            has_earlier_history: false,
            earlier_bytes: 0,
        };

        let retty_fps = vec![
            "fix Retty agent_chat cross-binding".to_string(),
            "select_best_session_candidate in mod.rs".to_string(),
        ];
        let ros_fps = vec![
            "mihomo-speed and meowby".to_string(),
            "container bridge ok".to_string(),
        ];

        assert_eq!(snapshot_matches_screen_fingerprints(&ros_snap, &retty_fps), 0);
        assert_eq!(snapshot_matches_screen_fingerprints(&ros_snap, &ros_fps), 2);

        let ros_cand = AgentSessionCandidate {
            id: "508b403a".into(),
            agent: AgentKind::Agy,
            path: "/tmp/508b403a.jsonl".into(),
            title: "ros".into(),
            cwd: Some("/Users/zfu/Downloads/ros".into()),
            modified_ms: 2000,
            file_bytes: 1000,
            cwd_match: false,
            fingerprint_hits: 0,
            exact_match: false,
        };
        let retty_cand = AgentSessionCandidate {
            id: "6ddbb913".into(),
            agent: AgentKind::Agy,
            path: "/tmp/6ddbb913.jsonl".into(),
            title: "retty".into(),
            cwd: Some("/Users/zfu/proj/android_proj/retty".into()),
            modified_ms: 1500,
            file_bytes: 2000,
            cwd_match: true,
            fingerprint_hits: 2,
            exact_match: false,
        };

        // 1) Exact PID match pointing to a different session switches immediately
        let disc_exact = SessionDiscoveryResult {
            exact_session_id: Some("6ddbb913".into()),
            candidates: vec![ros_cand.clone(), retty_cand.clone()],
        };
        let sw = pick_verified_rebind_candidate(
            "508b403a",
            "/tmp/508b403a.jsonl",
            &disc_exact,
            AgentKind::Agy,
            Some("/Users/zfu/proj/android_proj/retty"),
            LiveScreenSessionState::Ongoing,
            false,
        );
        assert_eq!(sw.flatten().map(|c| c.id.as_str()), Some("6ddbb913"));

        // 2) Exact PID match pointing to a brand-new session not on disk yet drops the stale binding
        let disc_fresh = SessionDiscoveryResult {
            exact_session_id: Some("brand-new-uuid".into()),
            candidates: vec![ros_cand.clone()],
        };
        let drop_res = pick_verified_rebind_candidate(
            "508b403a",
            "/tmp/508b403a.jsonl",
            &disc_fresh,
            AgentKind::Agy,
            Some("/Users/zfu/proj/android_proj/retty"),
            LiveScreenSessionState::Ongoing,
            false,
        );
        assert_eq!(drop_res, Some(None));

        // 3) Strong fingerprint conflict switches to proven candidate even without exact PID
        let disc_fp = SessionDiscoveryResult {
            exact_session_id: None,
            candidates: vec![ros_cand.clone(), retty_cand.clone()],
        };
        let fp_sw = pick_verified_rebind_candidate(
            "508b403a",
            "/tmp/508b403a.jsonl",
            &disc_fp,
            AgentKind::Agy,
            Some("/Users/zfu/proj/android_proj/retty"),
            LiveScreenSessionState::Ongoing,
            true,
        );
        assert_eq!(fp_sw.flatten().map(|c| c.id.as_str()), Some("6ddbb913"));

        // 4) False-alarm 0-hit probe (e.g. /model overlay on screen) with no proven alternative keeps current binding
        let unproven_other = AgentSessionCandidate {
            fingerprint_hits: 0,
            ..retty_cand
        };
        let disc_false_alarm = SessionDiscoveryResult {
            exact_session_id: None,
            candidates: vec![unproven_other, ros_cand],
        };
        let keep = pick_verified_rebind_candidate(
            "508b403a",
            "/tmp/508b403a.jsonl",
            &disc_false_alarm,
            AgentKind::Agy,
            Some("/Users/zfu/proj/android_proj/retty"),
            LiveScreenSessionState::Ongoing,
            true,
        );
        assert!(keep.is_none(), "false-alarm probe without proven alternative must keep current binding");
    }

    #[test]
    fn extracts_orchestrator_and_live_footer_models_across_wide_and_narrow_screens() {
        let wide_neon = "\
────────────────────────────────────────────────────────────
>
────────────────────────────────────────────────────────────
esc to cancel                           auto · Orchestrator · Gemini Neon · xhigh";
        let u1 = extract_vt_usage_and_limits(wide_neon, AgentKind::Agy);
        assert_eq!(u1.model.as_deref(), Some("Orchestrator (Neon)"));
        assert_eq!(u1.thinking_level.as_deref(), Some("XHigh"));
        assert_eq!(
            extract_vt_live_model(wide_neon).as_deref(),
            Some("Orchestrator (Neon)")
        );

        let no_auto_carbon = "\
────────────────────────────────────────────────────────────
esc to cancel                                Orchestrator · Gemini Carbon · high";
        let u2 = extract_vt_usage_and_limits(no_auto_carbon, AgentKind::Agy);
        assert_eq!(u2.model.as_deref(), Some("Orchestrator (Carbon)"));
        assert_eq!(u2.thinking_level.as_deref(), Some("High"));

        let narrow_phone = "\
────────────────────────────────────────
Press up to edit queued messages      auto · Orchest...";
        assert_eq!(
            extract_vt_live_model(narrow_phone).as_deref(),
            Some("Orchestrator")
        );
        let vt_narrow = extract_vt_usage_and_limits(narrow_phone, AgentKind::Agy);
        let merged = merge_usage(
            None,
            vt_narrow,
            Some("gemini-4-neon-xhigh"),
            AgentKind::Agy,
        )
        .expect("merged usage");
        assert_eq!(merged.model.as_deref(), Some("Orchestrator (Neon)"));
        assert_eq!(merged.thinking_level.as_deref(), Some("XHigh"));
        assert_eq!(merged.context_window, Some(1_000_000));
        assert!(!is_agy_third_party_model(merged.model.as_deref()));

        let plain_gemini = "? for shortcuts            auto · Gemini Neon · high";
        let u3 = extract_vt_usage_and_limits(plain_gemini, AgentKind::Agy);
        assert_eq!(u3.model.as_deref(), Some("Gemini Neon"));
        assert_eq!(u3.thinking_level.as_deref(), Some("High"));

        let claude_switch = "esc to cancel                              Claude Opus 4.6 · high";
        let u4 = extract_vt_usage_and_limits(claude_switch, AgentKind::Agy);
        assert_eq!(u4.model.as_deref(), Some("Claude Opus 4.6"));
        assert_eq!(u4.thinking_level.as_deref(), Some("High"));
        assert!(is_agy_third_party_model(u4.model.as_deref()));
    }
}
