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
    TimelineBlock, ToolCategory, TurnWorkSummary,
};
pub use parser::{detect_agent_from_jsonl, format_duration, parse_transcript};
pub use remote::{
    discover_host_sessions, encode_thumbnail_jpeg, fetch_transcript_snapshot, TranscriptTailCache,
};

/// Detect whether a terminal pane is currently running a supported AI coding agent
/// (Claude Code, Codex, or Antigravity `agy`) from its live `BlockMeta`.
pub fn detect_pane_agent(meta: Option<&BlockMeta>) -> AgentKind {
    let Some(m) = meta else {
        return AgentKind::Unknown;
    };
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
}
