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
pub mod parser;
pub mod remote;

use crate::state::host::{program_name, BlockMeta};
pub use model::{
    AgentChatCapabilities, AgentChatDriverKind, AgentConversationSnapshot, AgentImageRef,
    AgentKind, AgentSessionCandidate, AgentTaskItem, AgentTaskStatus, AgentToolCall, AgentTurn,
    AgentUsageSummary, QuotaWindow, SlashCommandKind, SlashCommandSpec, TimelineBlock,
    ToolCategory, TurnWorkSummary,
};
pub use parser::{detect_agent_from_jsonl, format_duration, parse_transcript};
pub use remote::{
    discover_host_sessions, encode_thumbnail_jpeg, fetch_transcript_snapshot, list_workspace_files,
    TranscriptTailCache,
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

fn is_plain_shell_process(raw: &str) -> bool {
    let trimmed = raw.trim().trim_start_matches('-');
    let base = trimmed
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(trimmed)
        .to_ascii_lowercase();
    let base = base.strip_suffix(".exe").unwrap_or(&base);
    matches!(
        base,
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
            | "login"
    )
}

/// Detect whether a terminal pane is currently running a supported AI coding agent
/// (Claude Code, Codex, or Antigravity `agy`) from its live `BlockMeta`.
pub fn detect_pane_agent(meta: Option<&BlockMeta>) -> AgentKind {
    let Some(m) = meta else {
        return AgentKind::Unknown;
    };
    if m.exited {
        return AgentKind::Unknown;
    }

    // When the live foreground process is already an idle shell (e.g. user ran `/exit` in
    // Claude/Codex/agy and returned to `zsh`), do NOT trust stale OSC terminal titles or
    // leftover `done`/`idle` status records — only trust an actively `working`/`blocked` status.
    let fg_is_plain_shell = m
        .process
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .is_some_and(is_plain_shell_process);
    if fg_is_plain_shell {
        for st in &m.statuses {
            if matches!(st.state.as_str(), "working" | "blocked") {
                if let Some(app) = st.effective_app.as_deref().or(st.app.as_deref()) {
                    let k = AgentKind::parse_hint(app);
                    if k != AgentKind::Unknown {
                        return k;
                    }
                }
            }
        }
        return AgentKind::Unknown;
    }

    if let Some(app) = m.app() {
        let k = AgentKind::parse_hint(app);
        if k != AgentKind::Unknown {
            return k;
        }
    }
    let prog = program_name(Some(m));
    let k = AgentKind::parse_hint(&prog);
    if k != AgentKind::Unknown {
        return k;
    }
    for candidate in [
        m.process.as_deref(),
        m.argv0.as_deref(),
        m.script.as_deref(),
        Some(m.title.as_str()),
    ]
    .into_iter()
    .flatten()
    {
        let k = AgentKind::parse_hint(candidate);
        if k != AgentKind::Unknown {
            return k;
        }
    }
    AgentKind::Unknown
}

/// Fallback agent detector inspecting the pane's live terminal screen text when `BlockMeta`
/// reports a generic wrapper process (e.g. `node`, `zsh`, or a versioned binary).
pub fn detect_agent_from_screen(plain_text: &str) -> AgentKind {
    let low = plain_text.to_ascii_lowercase();
    if low.contains("claude code") || low.contains("claude-sonnet") || low.contains("claude-opus") {
        return AgentKind::Claude;
    }
    if low.contains("openai codex") || low.contains("codex cli") || low.contains("gpt-5-codex") {
        return AgentKind::Codex;
    }
    if low.contains("antigravity") || low.contains("gemini 4") || low.contains("agy ") {
        return AgentKind::Agy;
    }
    AgentKind::Unknown
}

/// Extract distinctive text fingerprints from a live terminal screen (`RenderedFrame::plain_text`)
/// so host-side session discovery matches the EXACT transcript running in this pane—even when
/// multiple Claude Code, Codex, or Antigravity sessions are open in the same directory.
pub fn extract_screen_fingerprints(plain_text: &str) -> Vec<String> {
    let mut cleaned_lines: Vec<String> = Vec::new();
    for raw in plain_text.lines() {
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
        if fp.chars().count() >= 6 && !cleaned_lines.contains(&fp) {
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
    match agent {
        AgentKind::Claude => CLAUDE.to_vec(),
        AgentKind::Codex => CODEX.to_vec(),
        AgentKind::Agy => AGY.to_vec(),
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
        | "/bug" | "/feedback" | "/sandbox" | "/mention" | "/statusline" => {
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
        if low.contains("1m") || low.contains("gemini") {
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

/// Scrape context percentage, cost, subscription plan badge, and rate-limit / quota windows
/// (both single-line status bars like `5h 38% · 7d 62%` and multi-line `/usage` / `/status`
/// TUI dialogs like Claude Code's `Current session` / `Current week (all models)` blocks)
/// from a live `libghostty-vt` screen.
pub fn extract_vt_usage_and_limits(plain_text: &str, agent: AgentKind) -> AgentUsageSummary {
    let mut out = AgentUsageSummary::default();
    let non_empty: Vec<&str> = plain_text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let start = non_empty.len().saturating_sub(32);
    let screen = &non_empty[start..];

    let mut pending_section: Option<&'static str> = None;
    let mut last_recorded: Option<&'static str> = None;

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

    for line in screen {
        let low = line.to_ascii_lowercase();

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

        // 3. Detect multi-line `/usage` / `/status` section headers (e.g. Claude Code's
        //    `Current session` / `Current week (all models)` followed by progress bar + `Resets ...`).
        if low.contains("current session")
            || low.contains("session usage")
            || low.contains("5-hour")
            || low.contains("5 hour")
            || low.contains("five hour")
            || (low.contains("5h") && !low.contains('%'))
        {
            pending_section = Some("5h");
        } else if (low.contains("current week")
            || low.contains("weekly usage")
            || low.contains("weekly limit")
            || low.contains("7-day")
            || (low.contains("7d") && !low.contains('%')))
            && !(out.quota_windows.iter().any(|w| w.label == "7d")
                && (low.contains("sonnet only")
                    || low.contains("opus only")
                    || low.contains("claude and gpt")))
        {
            pending_section = Some("7d");
        } else if low.contains("sonnet only") || low.contains("opus only") || low.contains("extra usage") {
            // Do not overwrite the primary 7d bar with secondary per-model / extra-usage sub-bars
            pending_section = None;
        } else if low.starts_with("resets") {
            if let Some(lbl) = last_recorded {
                if let Some(hint) = extract_reset_line_hint(line) {
                    if let Some(existing) = out.quota_windows.iter_mut().find(|w| w.label == lbl) {
                        if existing.reset_hint.is_none() {
                            existing.reset_hint = Some(hint);
                        }
                    }
                }
            }
            continue;
        }

        // For Antigravity `/usage` text tables where both `Gemini Models` and `Claude and GPT models`
        // appear back-to-back, keep the first group's `5h` / `7d` once captured.
        let is_agy_secondary_row =
            agent == AgentKind::Agy && low.contains("claude and gpt");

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
            let reset_hint = extract_paren_hint(seg_trim);

            // Context window usage
            if seg_low.contains("ctx") || seg_low.contains("context") {
                out.context_percent = Some(used);
                matched_on_line = true;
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
                if is_agy_secondary_row && out.quota_windows.iter().any(|w| w.label == lbl) {
                    matched_on_line = true;
                    continue;
                }
                upsert_quota(&mut out.quota_windows, lbl, used, reset_hint);
                last_recorded = Some(lbl);
                pending_section = None;
                matched_on_line = true;
            }
        }

        // 5. If a progress-bar line carried only `% used` / `% left` right under a section header
        //    (e.g. Claude Code `/usage`: `████████░░░░  32% used`), bind it to `pending_section`.
        if !matched_on_line {
            if let Some(lbl) = pending_section {
                if let Some(pct) = find_percent_value(&low) {
                    let is_remaining = low.contains("left") || low.contains("remaining");
                    let used = if is_remaining {
                        100u8.saturating_sub(pct)
                    } else {
                        pct
                    };
                    let reset_hint = extract_paren_hint(line);
                    upsert_quota(&mut out.quota_windows, lbl, used, reset_hint);
                    last_recorded = Some(lbl);
                    pending_section = None;
                }
            }
        }
    }

    if out.plan_label.is_none() && !out.quota_windows.is_empty() {
        out.plan_label = Some(match agent {
            AgentKind::Claude => "Sub".to_string(),
            AgentKind::Codex => "Sub".to_string(),
            AgentKind::Agy => "Sub".to_string(),
            AgentKind::Unknown => "Sub".to_string(),
        });
    }
    out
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

    let wants_third_party = active_model.is_some_and(|m| {
        let low = m.to_ascii_lowercase();
        low.contains("claude")
            || low.contains("opus")
            || low.contains("sonnet")
            || low.contains("haiku")
            || low.contains("gpt")
            || low.contains("codex")
    });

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
    let trimmed = line.trim();
    let rest = trimmed
        .strip_prefix("Resets")
        .or_else(|| trimmed.strip_prefix("resets"))?
        .trim()
        .trim_start_matches(':')
        .trim();
    let rest = rest.strip_prefix("in ").unwrap_or(rest).trim();
    let before_paren = rest.split('(').next().unwrap_or(rest).trim();
    let compact = before_paren.split(" at ").next().unwrap_or(before_paren).trim();
    if compact.is_empty() || compact.len() > 20 {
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
    let mut merged = base.unwrap_or_default();
    if merged.model.is_none() {
        merged.model = vt.model.or_else(|| fallback_model.map(String::from));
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
}
