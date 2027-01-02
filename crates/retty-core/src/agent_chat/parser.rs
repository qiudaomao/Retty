//! Lenient, update-resilient JSONL transcript parsers for Claude Code, Codex, and Antigravity (`agy`).
//!
//! Converts raw line-delimited JSON logs into Retty's normalized `AgentConversationSnapshot`
//! with collapsed tool-call step groups, work duration summaries, inline image strips,
//! intermediate agent narration notes, and final Markdown responses.

use crate::agent_chat::model::{
    AgentChatDriverKind, AgentConversationSnapshot, AgentImageRef, AgentKind, AgentTaskItem,
    AgentTaskStatus, AgentToolCall, AgentTurn, AgentUsageSummary, QuotaWindow, TimelineBlock,
    ToolCategory, TurnWorkSummary,
};
use crate::image_preview::{
    decode_file_url_to_path, extract_http_url, is_image_extension, is_image_url,
};
use serde_json::Value;
use std::collections::{HashMap, HashSet};

#[derive(Clone, Debug)]
enum TaskMutation {
    Replace(Vec<AgentTaskItem>),
    Create {
        title: String,
        active_form: Option<String>,
    },
    Update {
        id: String,
        status: Option<AgentTaskStatus>,
        title: Option<String>,
        active_form: Option<String>,
        deleted: bool,
    },
}

/// Intermediate normalized event produced by any agent-specific JSONL parser.
#[derive(Clone, Debug)]
enum RawEvent {
    Title(String),
    Model(String),
    OrchestratorDetected,
    ThinkingLevel(String),
    ModeLabel(String),
    CostLabel(String),
    Cwd(String),
    Usage {
        context_tokens: u64,
        input_tokens: u64,
        output_tokens: u64,
        context_window: Option<u64>,
        plan_label: Option<String>,
        quota_windows: Vec<QuotaWindow>,
        is_cumulative: bool,
    },
    TaskUpdate(TaskMutation),
    UserMessage {
        text: String,
        images: Vec<AgentImageRef>,
        ts_ms: Option<u64>,
    },
    AssistantText {
        text: String,
        ts_ms: Option<u64>,
    },
    AssistantThinking {
        text: String,
        ts_ms: Option<u64>,
    },
    ToolCall {
        id: String,
        name: String,
        category: ToolCategory,
        title: String,
        input_preview: String,
        diff_preview: Option<String>,
        images: Vec<AgentImageRef>,
        ts_ms: Option<u64>,
    },
    ToolResult {
        call_id: Option<String>,
        output_preview: String,
        is_error: bool,
        images: Vec<AgentImageRef>,
        ts_ms: Option<u64>,
    },
}

/// Stateful incremental JSONL event parser for pure append-only transcript formats
/// (`Agy`, `Claude`, `Codex`). Allows `TranscriptTailCache` to parse only newly appended
/// bytes instead of re-deserializing multi-megabyte transcripts from line 1 on every update.
#[derive(Clone)]
enum IncrementalParserInner {
    Agy(AgyParserState),
    Claude(ClaudeParserState),
    Codex(CodexParserState),
}

#[derive(Clone)]
pub(crate) struct IncrementalTranscriptParser {
    requested_agent: AgentKind,
    inner: IncrementalParserInner,
    events: Vec<RawEvent>,
    prepend_epoch: usize,
}

impl IncrementalTranscriptParser {
    pub(crate) fn new(requested_agent: AgentKind, initial_jsonl: &str) -> Option<Self> {
        let effective = match requested_agent {
            AgentKind::Unknown => detect_agent_from_jsonl(initial_jsonl),
            other => other,
        };
        let mut inner = match effective {
            AgentKind::Agy => IncrementalParserInner::Agy(AgyParserState::default()),
            AgentKind::Claude => IncrementalParserInner::Claude(ClaudeParserState::default()),
            AgentKind::Codex => IncrementalParserInner::Codex(CodexParserState::default()),
            // Tree-structured (Pi/OMP) or full-export SQLite (OpenCode/Hermes) formats
            // fall back to full snapshot parsing when content actually changes.
            AgentKind::Omp
            | AgentKind::Pi
            | AgentKind::OpenCode
            | AgentKind::Hermes
            | AgentKind::Unknown => return None,
        };
        let mut events = Vec::new();
        match &mut inner {
            IncrementalParserInner::Agy(st) => st.feed(initial_jsonl, &mut events),
            IncrementalParserInner::Claude(st) => st.feed(initial_jsonl, &mut events),
            IncrementalParserInner::Codex(st) => st.feed(initial_jsonl, &mut events),
        }
        Some(Self {
            requested_agent,
            inner,
            events,
            prepend_epoch: 0,
        })
    }

    pub(crate) fn requested_agent(&self) -> AgentKind {
        self.requested_agent
    }

    pub(crate) fn feed_chunk(&mut self, chunk: &str) {
        if chunk.is_empty() {
            return;
        }
        match &mut self.inner {
            IncrementalParserInner::Agy(st) => st.feed(chunk, &mut self.events),
            IncrementalParserInner::Claude(st) => st.feed(chunk, &mut self.events),
            IncrementalParserInner::Codex(st) => st.feed(chunk, &mut self.events),
        }
    }

    pub(crate) fn prepend_chunk(&mut self, earlier_chunk: &str) {
        if earlier_chunk.is_empty() {
            return;
        }
        self.prepend_epoch = self.prepend_epoch.wrapping_add(1);
        let mut earlier_events = Vec::new();
        match &self.inner {
            IncrementalParserInner::Agy(_) => {
                let mut st = AgyParserState {
                    id_prefix: format!("p{}-", self.prepend_epoch),
                    ..Default::default()
                };
                st.feed(earlier_chunk, &mut earlier_events);
            }
            IncrementalParserInner::Claude(_) => {
                let mut st = ClaudeParserState::default();
                st.feed(earlier_chunk, &mut earlier_events);
            }
            IncrementalParserInner::Codex(_) => {
                let mut st = CodexParserState::default();
                st.feed(earlier_chunk, &mut earlier_events);
            }
        }
        if !earlier_events.is_empty() {
            earlier_events.append(&mut self.events);
            self.events = earlier_events;
        }
    }

    pub(crate) fn build_snapshot(
        &self,
        session_id: &str,
        session_path: &str,
        fallback_title: &str,
        file_bytes: u64,
        is_working: bool,
    ) -> AgentConversationSnapshot {
        build_snapshot(
            self.requested_agent,
            session_id,
            session_path,
            fallback_title,
            self.events.clone(),
            file_bytes,
            is_working,
        )
    }
}

/// Parse a full or tailed JSONL transcript string into a normalized conversation snapshot.
pub fn parse_transcript(
    agent: AgentKind,
    session_id: &str,
    session_path: &str,
    fallback_title: &str,
    raw_jsonl: &str,
    file_bytes: u64,
    is_working: bool,
) -> AgentConversationSnapshot {
    let events = match agent {
        AgentKind::Claude => parse_claude_events(raw_jsonl),
        AgentKind::Codex => parse_codex_events(raw_jsonl),
        AgentKind::Agy => parse_agy_events(raw_jsonl),
        AgentKind::Omp | AgentKind::Pi => parse_pi_family_events(raw_jsonl),
        AgentKind::OpenCode => parse_opencode_events(raw_jsonl),
        AgentKind::Hermes => parse_hermes_events(raw_jsonl),
        AgentKind::Unknown => {
            // Auto-detect based on first valid JSON line
            let detected = detect_agent_from_jsonl(raw_jsonl);
            match detected {
                AgentKind::Claude => parse_claude_events(raw_jsonl),
                AgentKind::Codex => parse_codex_events(raw_jsonl),
                AgentKind::Agy => parse_agy_events(raw_jsonl),
                AgentKind::Omp | AgentKind::Pi => parse_pi_family_events(raw_jsonl),
                AgentKind::OpenCode => parse_opencode_events(raw_jsonl),
                AgentKind::Hermes => parse_hermes_events(raw_jsonl),
                AgentKind::Unknown => Vec::new(),
            }
        }
    };

    build_snapshot(
        agent,
        session_id,
        session_path,
        fallback_title,
        events,
        file_bytes,
        is_working,
    )
}

pub fn detect_agent_from_jsonl(raw_jsonl: &str) -> AgentKind {
    let mut saw_pi_family = false;
    for line in raw_jsonl.lines().take(30) {
        let trimmed = line.trim();
        if trimmed.is_empty() || !trimmed.starts_with('{') {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        if let Some(t) = v.get("type").and_then(|x| x.as_str()) {
            match t {
                "USER_INPUT" | "PLANNER_RESPONSE" | "GENERIC" | "SYSTEM_MESSAGE" => {
                    return AgentKind::Agy;
                }
                "session_meta" | "event_msg" | "response_item" | "turn_context"
                | "function_call" | "function_call_output" => {
                    return AgentKind::Codex;
                }
                "ai-title" | "permission-mode" | "file-history-snapshot" | "assistant" => {
                    return AgentKind::Claude;
                }
                "title" | "title_change" | "model_usage" => {
                    return AgentKind::Omp;
                }
                "opencode_session" | "opencode_message" => {
                    return AgentKind::OpenCode;
                }
                "hermes_session" | "hermes_message" => {
                    return AgentKind::Hermes;
                }
                "session" | "model_change" | "thinking_level_change" | "compaction"
                | "branch_summary" | "session_info" => {
                    if v.get("runtime").is_some() {
                        return AgentKind::Omp;
                    }
                    saw_pi_family = true;
                }
                "message" if v.get("message").is_some() => {
                    if v.get("runtime").is_some() {
                        return AgentKind::Omp;
                    }
                    saw_pi_family = true;
                }
                _ => {}
            }
        }
        if v.get("step_index").is_some() {
            return AgentKind::Agy;
        }
    }
    if saw_pi_family {
        AgentKind::Pi
    } else {
        AgentKind::Unknown
    }
}

// ============================================================================
// 1. Claude Code JSONL Parser
// ============================================================================

#[derive(Clone, Default)]
struct ClaudeParserState {
    seen_tool_ids: HashSet<String>,
    seen_text_keys: HashSet<(String, String)>,
    seen_thinking_keys: HashSet<(String, String)>,
}

fn parse_claude_events(raw_jsonl: &str) -> Vec<RawEvent> {
    let mut events = Vec::new();
    let mut state = ClaudeParserState::default();
    state.feed(raw_jsonl, &mut events);
    events
}

impl ClaudeParserState {
    fn feed(&mut self, raw_jsonl: &str, events: &mut Vec<RawEvent>) {
        let seen_tool_ids = &mut self.seen_tool_ids;
        let seen_text_keys = &mut self.seen_text_keys;
        let seen_thinking_keys = &mut self.seen_thinking_keys;

        for line in raw_jsonl.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || !trimmed.starts_with('{') {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };

        // Ignore subagent sidechains & synthetic meta injections
        if v.get("isSidechain").and_then(|b| b.as_bool()) == Some(true) {
            continue;
        }
        if v.get("isMeta").and_then(|b| b.as_bool()) == Some(true) {
            continue;
        }

        let ts_ms = v
            .get("timestamp")
            .and_then(|t| t.as_str())
            .and_then(parse_iso_ms);

        if let Some(cwd) = v.get("cwd").and_then(|c| c.as_str()).filter(|s| !s.is_empty()) {
            events.push(RawEvent::Cwd(cwd.to_string()));
        }

        let Some(rec_type) = v.get("type").and_then(|t| t.as_str()) else {
            continue;
        };

        match rec_type {
            "ai-title" => {
                if let Some(t) = v.get("aiTitle").and_then(|x| x.as_str()) {
                    let clean = t.trim();
                    if !clean.is_empty() {
                        events.push(RawEvent::Title(clean.to_string()));
                    }
                }
            }
            "user" => {
                let Some(msg) = v.get("message") else { continue };
                let content = msg.get("content");
                match content {
                    Some(Value::String(s)) => {
                        let cleaned = clean_claude_user_text(s);
                        if !cleaned.is_empty() {
                            let images = extract_image_refs_from_text(&cleaned);
                            events.push(RawEvent::UserMessage {
                                text: cleaned,
                                images,
                                ts_ms,
                            });
                        }
                    }
                    Some(Value::Array(blocks)) => {
                        let mut text_parts = Vec::new();
                        let mut user_images = Vec::new();
                        let mut has_tool_results = false;
                        for block in blocks {
                            let btype = block.get("type").and_then(|t| t.as_str()).unwrap_or("");
                            match btype {
                                "tool_result" => {
                                    has_tool_results = true;
                                    let call_id = block
                                        .get("tool_use_id")
                                        .and_then(|x| x.as_str())
                                        .map(String::from);
                                    let is_error = block
                                        .get("is_error")
                                        .and_then(|b| b.as_bool())
                                        .unwrap_or(false);
                                    let out = extract_claude_tool_result_text(
                                        block.get("content"),
                                        v.get("toolUseResult"),
                                    );
                                    events.push(RawEvent::ToolResult {
                                        call_id,
                                        output_preview: truncate_preview(&out, 1200),
                                        is_error,
                                        images: Vec::new(),
                                        ts_ms,
                                    });
                                }
                                "text" => {
                                    if let Some(t) = block.get("text").and_then(|x| x.as_str()) {
                                        let cleaned = clean_claude_user_text(t);
                                        if !cleaned.is_empty() {
                                            user_images
                                                .extend(extract_image_refs_from_text(&cleaned));
                                            text_parts.push(cleaned);
                                        }
                                    }
                                }
                                "image" => {
                                    if let Some(src) = block
                                        .get("source")
                                        .and_then(|s| s.get("path").or_else(|| s.get("url")))
                                        .and_then(|x| x.as_str())
                                    {
                                        if let Some(img) = make_image_ref(src, None) {
                                            user_images.push(img);
                                        }
                                    }
                                }
                                _ => {}
                            }
                        }
                        if !has_tool_results && (!text_parts.is_empty() || !user_images.is_empty())
                        {
                            events.push(RawEvent::UserMessage {
                                text: text_parts.join("\n"),
                                images: dedup_images(user_images),
                                ts_ms,
                            });
                        }
                    }
                    _ => {}
                }
            }
            "assistant" => {
                let Some(msg) = v.get("message") else { continue };
                if let Some(model) = msg.get("model").and_then(|m| m.as_str()) {
                    if !model.trim().is_empty() && model != "<synthetic>" {
                        events.push(RawEvent::Model(model.to_string()));
                    }
                }
                if let Some(u) = msg.get("usage").and_then(|x| x.as_object()) {
                    let inp = u.get("input_tokens").and_then(|x| x.as_u64()).unwrap_or(0);
                    let cache_create = u
                        .get("cache_creation_input_tokens")
                        .and_then(|x| x.as_u64())
                        .unwrap_or(0);
                    let cache_read = u
                        .get("cache_read_input_tokens")
                        .and_then(|x| x.as_u64())
                        .unwrap_or(0);
                    let out_tok = u.get("output_tokens").and_then(|x| x.as_u64()).unwrap_or(0);
                    let ctx = inp.saturating_add(cache_create).saturating_add(cache_read);
                    if ctx > 0 || out_tok > 0 {
                        events.push(RawEvent::Usage {
                            context_tokens: ctx,
                            input_tokens: ctx,
                            output_tokens: out_tok,
                            context_window: None,
                            plan_label: None,
                            quota_windows: Vec::new(),
                            is_cumulative: false,
                        });
                    }
                }
                let msg_id = msg
                    .get("id")
                    .and_then(|x| x.as_str())
                    .or_else(|| v.get("uuid").and_then(|x| x.as_str()))
                    .unwrap_or("")
                    .to_string();

                let Some(blocks) = msg.get("content").and_then(|c| c.as_array()) else {
                    continue;
                };
                for block in blocks {
                    let btype = block.get("type").and_then(|t| t.as_str()).unwrap_or("");
                    match btype {
                        "thinking" => {
                            if let Some(t) = block.get("thinking").and_then(|x| x.as_str()) {
                                let trimmed = t.trim();
                                if !trimmed.is_empty() {
                                    let key = (msg_id.clone(), trimmed.chars().take(64).collect());
                                    if seen_thinking_keys.insert(key) {
                                        events.push(RawEvent::AssistantThinking {
                                            text: trimmed.to_string(),
                                            ts_ms,
                                        });
                                    }
                                }
                            }
                        }
                        "text" => {
                            if let Some(t) = block.get("text").and_then(|x| x.as_str()) {
                                let trimmed = t.trim();
                                if !trimmed.is_empty() {
                                    let key = (msg_id.clone(), trimmed.chars().take(80).collect());
                                    if seen_text_keys.insert(key) {
                                        events.push(RawEvent::AssistantText {
                                            text: trimmed.to_string(),
                                            ts_ms,
                                        });
                                    }
                                }
                            }
                        }
                        "tool_use" => {
                            let id = block
                                .get("id")
                                .and_then(|x| x.as_str())
                                .unwrap_or("")
                                .to_string();
                            if !id.is_empty() && !seen_tool_ids.insert(id.clone()) {
                                continue;
                            }
                            let name = block
                                .get("name")
                                .and_then(|x| x.as_str())
                                .unwrap_or("tool")
                                .to_string();
                            let input = block.get("input").cloned().unwrap_or(Value::Null);
                            if let Some(tm) = extract_task_mutation(&name, &input) {
                                events.push(RawEvent::TaskUpdate(tm));
                                continue;
                            }
                            let (category, title, input_preview, diff_preview, images) =
                                classify_tool_call(&name, &input);
                            events.push(RawEvent::ToolCall {
                                id,
                                name,
                                category,
                                title,
                                input_preview,
                                diff_preview,
                                images,
                                ts_ms,
                            });
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    }
}

fn is_claude_synthetic_user_msg(s: &str) -> bool {
    let trimmed = s.trim();
    trimmed.starts_with("<local-command-caveat>")
        || trimmed.starts_with("<command-name>")
        || trimmed.starts_with("<local-command-stdout>")
        || trimmed.starts_with("<local-command-stderr>")
        || trimmed.starts_with("<task-notification>")
        || trimmed.starts_with("<system-reminder>")
        || trimmed.starts_with("<teammate-message")
        || trimmed == "[Request interrupted by user]"
}

fn strip_xml_tag_blocks(input: &str, open_tag: &str, close_tag: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find(open_tag) {
        out.push_str(&rest[..start]);
        let after_open = &rest[start + open_tag.len()..];
        if let Some(end) = after_open.find(close_tag) {
            rest = &after_open[end + close_tag.len()..];
        } else {
            // Unclosed tag: keep remainder verbatim so a user's literal mention isn't lost.
            out.push_str(&rest[start..]);
            rest = "";
            break;
        }
    }
    out.push_str(rest);
    out
}

fn clean_claude_user_text(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() || is_claude_synthetic_user_msg(trimmed) {
        return String::new();
    }
    let stripped = strip_xml_tag_blocks(trimmed, "<task-notification>", "</task-notification>");
    let stripped = strip_xml_tag_blocks(&stripped, "<system-reminder>", "</system-reminder>");
    let cleaned = stripped.trim();
    if cleaned.is_empty() || is_claude_synthetic_user_msg(cleaned) {
        String::new()
    } else {
        cleaned.to_string()
    }
}

fn extract_claude_tool_result_text(content: Option<&Value>, tool_use_result: Option<&Value>) -> String {
    if let Some(tur) = tool_use_result {
        if let Some(s) = tur.as_str() {
            if !s.trim().is_empty() {
                return s.to_string();
            }
        }
        if let Some(obj) = tur.as_object() {
            let stdout = obj.get("stdout").and_then(|v| v.as_str()).unwrap_or("");
            let stderr = obj.get("stderr").and_then(|v| v.as_str()).unwrap_or("");
            if !stdout.is_empty() || !stderr.is_empty() {
                return if stderr.is_empty() {
                    stdout.to_string()
                } else if stdout.is_empty() {
                    stderr.to_string()
                } else {
                    format!("{stdout}\n{stderr}")
                };
            }
        }
    }
    match content {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(arr)) => arr
            .iter()
            .filter_map(|b| b.get("text").and_then(|t| t.as_str()))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

// ============================================================================
// 2. Codex JSONL Parser (handles both modern wrapped & legacy top-level eras)
// ============================================================================

#[derive(Clone, Default)]
struct CodexParserState {
    last_agent_text: Option<String>,
    last_user_text: Option<String>,
}

fn parse_codex_events(raw_jsonl: &str) -> Vec<RawEvent> {
    let mut events = Vec::new();
    let mut state = CodexParserState::default();
    state.feed(raw_jsonl, &mut events);
    events
}

impl CodexParserState {
    fn feed(&mut self, raw_jsonl: &str, events: &mut Vec<RawEvent>) {
        let last_agent_text = &mut self.last_agent_text;
        let last_user_text = &mut self.last_user_text;

        for line in raw_jsonl.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || !trimmed.starts_with('{') {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };

        let ts_ms = v
            .get("timestamp")
            .and_then(|t| t.as_str())
            .and_then(parse_iso_ms);
        let rec_type = v.get("type").and_then(|t| t.as_str()).unwrap_or("");

        match rec_type {
            "session_meta" => {
                if let Some(p) = v.get("payload") {
                    if let Some(cwd) = p.get("cwd").and_then(|x| x.as_str()).filter(|s| !s.is_empty()) {
                        events.push(RawEvent::Cwd(cwd.to_string()));
                    }
                    if let Some(m) = p.get("model").and_then(|x| x.as_str()).filter(|s| !s.is_empty()) {
                        events.push(RawEvent::Model(m.to_string()));
                    }
                }
            }
            "turn_context" => {
                if let Some(p) = v.get("payload") {
                    if let Some(m) = p.get("model").and_then(|x| x.as_str()).filter(|s| !s.is_empty()) {
                        events.push(RawEvent::Model(m.to_string()));
                    }
                    if let Some(eff) = p
                        .get("effort")
                        .or_else(|| p.get("reasoning_effort"))
                        .or_else(|| p.pointer("/collaboration_mode/settings/reasoning_effort"))
                        .and_then(|x| x.as_str())
                        .and_then(crate::agent_chat::normalize_thinking_level)
                    {
                        events.push(RawEvent::ThinkingLevel(eff.to_string()));
                    }
                    if let Some(cwd) = p.get("cwd").and_then(|x| x.as_str()).filter(|s| !s.is_empty()) {
                        events.push(RawEvent::Cwd(cwd.to_string()));
                    }
                }
            }
            "event_msg" => {
                let Some(p) = v.get("payload") else { continue };
                let sub = p.get("type").and_then(|t| t.as_str()).unwrap_or("");
                match sub {
                    "thread_settings_applied" => {
                        if let Some(m) = p
                            .get("thread_settings")
                            .and_then(|ts| ts.get("model"))
                            .and_then(|x| x.as_str())
                        {
                            events.push(RawEvent::Model(m.to_string()));
                        }
                        if let Some(eff) = p
                            .get("thread_settings")
                            .and_then(|ts| ts.get("reasoning_effort").or_else(|| ts.get("effort")))
                            .and_then(|x| x.as_str())
                            .and_then(crate::agent_chat::normalize_thinking_level)
                        {
                            events.push(RawEvent::ThinkingLevel(eff.to_string()));
                        }
                    }
                    "user_message" => {
                        let raw = p
                            .get("message")
                            .or_else(|| p.get("text"))
                            .and_then(|x| x.as_str())
                            .unwrap_or("");
                        let cleaned = clean_user_prompt(raw);
                        if !cleaned.is_empty() && last_user_text.as_deref() != Some(cleaned.as_str())
                        {
                            *last_user_text = Some(cleaned.clone());
                            let mut images = extract_image_refs_from_text(&cleaned);
                            if let Some(arr) = p.get("local_images").or_else(|| p.get("images")).and_then(|x| x.as_array()) {
                                for item in arr {
                                    if let Some(s) = item.as_str() {
                                        if let Some(img) = make_image_ref(s, None) {
                                            images.push(img);
                                        }
                                    }
                                }
                            }
                            events.push(RawEvent::UserMessage {
                                text: cleaned,
                                images: dedup_images(images),
                                ts_ms,
                            });
                        }
                    }
                    "agent_message" => {
                        let raw = p
                            .get("message")
                            .or_else(|| p.get("text"))
                            .and_then(|x| x.as_str())
                            .unwrap_or("")
                            .trim();
                        if !raw.is_empty() && last_agent_text.as_deref() != Some(raw) {
                            *last_agent_text = Some(raw.to_string());
                            events.push(RawEvent::AssistantText {
                                text: raw.to_string(),
                                ts_ms,
                            });
                        }
                    }
                    "agent_reasoning" => {
                        if let Some(t) = p.get("text").and_then(|x| x.as_str()).map(str::trim) {
                            if !t.is_empty() {
                                events.push(RawEvent::AssistantThinking {
                                    text: t.to_string(),
                                    ts_ms,
                                });
                            }
                        }
                    }
                    "token_count" => {
                        let info = p.get("info");
                        let last = info.and_then(|i| i.get("last_token_usage"));
                        let total = info.and_then(|i| i.get("total_token_usage"));
                        let ctx_win = info
                            .and_then(|i| i.get("model_context_window"))
                            .and_then(|x| x.as_u64());
                        let ctx_tok = last
                            .and_then(|u| {
                                let i = u.get("input_tokens").and_then(|x| x.as_u64()).unwrap_or(0);
                                let c = u.get("cached_input_tokens").and_then(|x| x.as_u64()).unwrap_or(0);
                                let t = u.get("total_tokens").and_then(|x| x.as_u64()).unwrap_or(0);
                                let sum = i.max(i.saturating_add(c));
                                Some(if sum > 0 { sum } else { t })
                            })
                            .unwrap_or(0);
                        let tot_in = total
                            .and_then(|u| u.get("input_tokens").and_then(|x| x.as_u64()))
                            .unwrap_or(ctx_tok);
                        let tot_out = total
                            .and_then(|u| u.get("output_tokens").and_then(|x| x.as_u64()))
                            .unwrap_or(0);

                        let rl = p.get("rate_limits");
                        let plan_label = rl
                            .and_then(|r| r.get("plan_type"))
                            .and_then(|x| x.as_str())
                            .filter(|s| !s.trim().is_empty())
                            .map(format_plan_name);
                        let mut quota_windows = Vec::new();
                        if let Some(r) = rl {
                            for (key, fallback_lbl) in [("primary", "5h"), ("secondary", "7d")] {
                                if let Some(win) = r.get(key).and_then(|x| x.as_object()) {
                                    if let Some(pct_f) = win.get("used_percent").and_then(|x| x.as_f64()) {
                                        let mins = win.get("window_minutes").and_then(|x| x.as_u64());
                                        let lbl = match mins {
                                            Some(m) if m >= 6 * 24 * 60 => "7d".to_string(),
                                            Some(m) if m >= 24 * 60 => format!("{}d", (m + 720) / 1440),
                                            Some(m) if m >= 60 => format!("{}h", (m + 30) / 60),
                                            _ => fallback_lbl.to_string(),
                                        };
                                        quota_windows.push(QuotaWindow {
                                            label: lbl,
                                            used_percent: pct_f.round().clamp(0.0, 100.0) as u8,
                                            reset_hint: None,
                                        });
                                    }
                                }
                            }
                        }
                        if ctx_tok > 0 || tot_in > 0 || tot_out > 0 || !quota_windows.is_empty() {
                            events.push(RawEvent::Usage {
                                context_tokens: ctx_tok,
                                input_tokens: tot_in,
                                output_tokens: tot_out,
                                context_window: ctx_win,
                                plan_label,
                                quota_windows,
                                is_cumulative: true,
                            });
                        }
                    }
                    _ => {}
                }
            }
            "response_item" => {
                let Some(p) = v.get("payload") else { continue };
                parse_codex_item(p, ts_ms, events, last_user_text, last_agent_text);
            }
            // Legacy top-level Codex rollout records
            "message" | "reasoning" | "function_call" | "function_call_output"
            | "custom_tool_call" | "custom_tool_call_output" => {
                parse_codex_item(&v, ts_ms, events, last_user_text, last_agent_text);
            }
            _ => {}
        }
    }
    }
}

fn parse_codex_item(
    item: &Value,
    ts_ms: Option<u64>,
    events: &mut Vec<RawEvent>,
    last_user_text: &mut Option<String>,
    last_agent_text: &mut Option<String>,
) {
    let itype = item.get("type").and_then(|t| t.as_str()).unwrap_or("");
    match itype {
        "message" => {
            let role = item.get("role").and_then(|r| r.as_str()).unwrap_or("");
            if role == "developer" || role == "system" {
                return;
            }
            let text = extract_codex_content_text(item.get("content"));
            let trimmed = text.trim();
            if trimmed.is_empty() {
                return;
            }
            if role == "user" {
                // Codex injects <environment_context> / <AGENTS.md> user blocks; skip system wrappers
                if trimmed.starts_with("<environment_context>")
                    || trimmed.starts_with("# AGENTS.md instructions")
                    || trimmed.starts_with("<permissions instructions>")
                {
                    return;
                }
                let cleaned = clean_user_prompt(trimmed);
                if !cleaned.is_empty() && last_user_text.as_deref() != Some(cleaned.as_str()) {
                    *last_user_text = Some(cleaned.clone());
                    let images = extract_image_refs_from_text(&cleaned);
                    events.push(RawEvent::UserMessage {
                        text: cleaned,
                        images,
                        ts_ms,
                    });
                }
            } else if role == "assistant" {
                if last_agent_text.as_deref() != Some(trimmed) {
                    *last_agent_text = Some(trimmed.to_string());
                    events.push(RawEvent::AssistantText {
                        text: trimmed.to_string(),
                        ts_ms,
                    });
                }
            }
        }
        "reasoning" => {
            if let Some(arr) = item.get("summary").and_then(|s| s.as_array()) {
                let text = arr
                    .iter()
                    .filter_map(|b| b.get("text").and_then(|t| t.as_str()))
                    .collect::<Vec<_>>()
                    .join("\n");
                let trimmed = text.trim();
                if !trimmed.is_empty() {
                    events.push(RawEvent::AssistantThinking {
                        text: trimmed.to_string(),
                        ts_ms,
                    });
                }
            }
        }
        "function_call" | "custom_tool_call" => {
            let call_id = item
                .get("call_id")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string();
            let name = item
                .get("name")
                .and_then(|x| x.as_str())
                .unwrap_or("tool")
                .to_string();
            let args_val = match item.get("arguments").or_else(|| item.get("input")) {
                Some(Value::String(s)) => {
                    serde_json::from_str::<Value>(s).unwrap_or_else(|_| Value::String(s.clone()))
                }
                Some(other) => other.clone(),
                None => Value::Null,
            };
            if let Some(tm) = extract_task_mutation(&name, &args_val) {
                events.push(RawEvent::TaskUpdate(tm));
                return;
            }
            let (category, title, input_preview, diff_preview, images) =
                classify_tool_call(&name, &args_val);
            events.push(RawEvent::ToolCall {
                id: call_id,
                name,
                category,
                title,
                input_preview,
                diff_preview,
                images,
                ts_ms,
            });
        }
        "function_call_output" | "custom_tool_call_output" => {
            let call_id = item
                .get("call_id")
                .and_then(|x| x.as_str())
                .map(String::from);
            let output_raw = item
                .get("output")
                .and_then(|x| x.as_str())
                .unwrap_or("");
            let is_error = output_raw.contains("Exit code: ")
                && !output_raw.contains("Exit code: 0");
            events.push(RawEvent::ToolResult {
                call_id,
                output_preview: truncate_preview(output_raw, 1200),
                is_error,
                images: Vec::new(),
                ts_ms,
            });
        }
        _ => {}
    }
}

fn extract_codex_content_text(content: Option<&Value>) -> String {
    match content {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(arr)) => arr
            .iter()
            .filter_map(|b| {
                let bt = b.get("type").and_then(|x| x.as_str()).unwrap_or("");
                if matches!(bt, "input_text" | "output_text" | "text") {
                    b.get("text").and_then(|t| t.as_str())
                } else {
                    None
                }
            })
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

// ============================================================================
// 3. Antigravity CLI (`agy`) JSONL Parser
// ============================================================================

#[derive(Clone, Default)]
struct AgyParserState {
    pending_call_ids: Vec<String>,
    synthetic_id: usize,
    id_prefix: String,
}

fn parse_agy_events(raw_jsonl: &str) -> Vec<RawEvent> {
    let mut events = Vec::new();
    let mut state = AgyParserState::default();
    state.feed(raw_jsonl, &mut events);
    events
}

impl AgyParserState {
    fn feed(&mut self, raw_jsonl: &str, events: &mut Vec<RawEvent>) {
        let pending_call_ids = &mut self.pending_call_ids;

        for line in raw_jsonl.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || !trimmed.starts_with('{') {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };

        let ts_ms = v
            .get("created_at")
            .and_then(|t| t.as_str())
            .and_then(parse_iso_ms);
        let rec_type = v.get("type").and_then(|t| t.as_str()).unwrap_or("");

        match rec_type {
            "USER_INPUT" => {
                pending_call_ids.clear();
                let raw_content = v.get("content").and_then(|c| c.as_str()).unwrap_or("");
                let cleaned = clean_agy_user_input(raw_content);
                let mut images = extract_image_refs_from_text(raw_content);
                if let Some(media) = v.get("media").and_then(|m| m.as_array()) {
                    for m in media {
                        let uri = m.get("uri").and_then(|u| u.as_str()).unwrap_or("");
                        let mime = m.get("mime_type").and_then(|u| u.as_str()).map(String::from);
                        if let Some(img) = make_image_ref(uri, mime) {
                            images.push(img);
                        }
                    }
                }
                if !cleaned.is_empty() || !images.is_empty() {
                    events.push(RawEvent::UserMessage {
                        text: cleaned,
                        images: dedup_images(images),
                        ts_ms,
                    });
                }
            }
            "PLANNER_RESPONSE" => {
                if let Some(m) = v.get("model").and_then(|x| x.as_str()).filter(|s| !s.is_empty()) {
                    events.push(RawEvent::Model(m.to_string()));
                }
                let inp = v.get("input_tokens").and_then(|x| x.as_u64()).unwrap_or(0);
                let cache_read = v.get("cache_read_tokens").and_then(|x| x.as_u64()).unwrap_or(0);
                let out_tok = v.get("output_tokens").and_then(|x| x.as_u64()).unwrap_or(0);
                let ctx = inp.saturating_add(cache_read);
                if ctx > 0 || out_tok > 0 {
                    events.push(RawEvent::Usage {
                        context_tokens: ctx,
                        input_tokens: ctx,
                        output_tokens: out_tok,
                        context_window: None,
                        plan_label: None,
                        quota_windows: Vec::new(),
                        is_cumulative: false,
                    });
                }
                if let Some(th) = v.get("thinking").and_then(|x| x.as_str()).map(str::trim) {
                    if !th.is_empty() {
                        events.push(RawEvent::AssistantThinking {
                            text: th.to_string(),
                            ts_ms,
                        });
                    }
                }
                if let Some(content) = v.get("content").and_then(|x| x.as_str()).map(str::trim) {
                    if !content.is_empty() {
                        events.push(RawEvent::AssistantText {
                            text: content.to_string(),
                            ts_ms,
                        });
                    }
                }
                if let Some(calls) = v.get("tool_calls").and_then(|x| x.as_array()) {
                    for call in calls {
                        self.synthetic_id += 1;
                        let call_id = call
                            .get("id")
                            .and_then(|x| x.as_str())
                            .map(String::from)
                            .unwrap_or_else(|| format!("agy-{}tc-{}", self.id_prefix, self.synthetic_id));
                        let name = call
                            .get("name")
                            .and_then(|x| x.as_str())
                            .unwrap_or("tool")
                            .to_string();
                        let args = call.get("args").cloned().unwrap_or(Value::Null);
                        if let Some(tm) = extract_task_mutation(&name, &args) {
                            pending_call_ids.push("__skip_task__".to_string());
                            events.push(RawEvent::TaskUpdate(tm));
                            continue;
                        }
                        let (category, title, input_preview, diff_preview, images) =
                            classify_tool_call(&name, &args);
                        pending_call_ids.push(call_id.clone());
                        events.push(RawEvent::ToolCall {
                            id: call_id,
                            name,
                            category,
                            title,
                            input_preview,
                            diff_preview,
                            images,
                            ts_ms,
                        });
                    }
                }
            }
            "GENERIC" | "TOOL_RESULT" => {
                let exit_code = v.get("exit_code").and_then(|x| x.as_i64());
                let is_error = exit_code.is_some_and(|c| c != 0)
                    || v.get("status")
                        .and_then(|s| s.as_str())
                        .is_some_and(|s| s.eq_ignore_ascii_case("ERROR") || s.eq_ignore_ascii_case("FAILED"));
                let content = v.get("content").and_then(|c| c.as_str()).unwrap_or("");
                let call_id = if !pending_call_ids.is_empty() {
                    Some(pending_call_ids.remove(0))
                } else {
                    None
                };
                if call_id.as_deref() == Some("__skip_task__") {
                    continue;
                }
                events.push(RawEvent::ToolResult {
                    call_id,
                    output_preview: truncate_preview(content, 1200),
                    is_error,
                    images: Vec::new(),
                    ts_ms,
                });
            }
            "SYSTEM_MESSAGE" => {
                if let Some(content) = v.get("content").and_then(|c| c.as_str()) {
                    if content.contains("this turn runs on the execution model")
                        || content.contains("this turn runs on the planning model")
                        || content.contains("[plan review]")
                    {
                        events.push(RawEvent::OrchestratorDetected);
                    }
                }
            }
            _ => {}
        }
    }
    }
}

fn clean_agy_user_input(raw: &str) -> String {
    // agy wraps prompts in <USER_REQUEST>...</USER_REQUEST> + <ADDITIONAL_METADATA>...
    if let Some(start) = raw.find("<USER_REQUEST>") {
        let after = &raw[start + "<USER_REQUEST>".len()..];
        let body = if let Some(end) = after.find("</USER_REQUEST>") {
            &after[..end]
        } else {
            after
        };
        return body.trim().to_string();
    }
    clean_user_prompt(raw)
}

fn clean_user_prompt(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.starts_with("<task-notification>") || trimmed.starts_with("<system-reminder>") {
        return String::new();
    }
    trimmed.to_string()
}

// ============================================================================
// 4. Pi (`pi-coding-agent`) & Oh My Pi (`omp`) JSONL Tree Parser
// ============================================================================

fn parse_pi_family_events(raw_jsonl: &str) -> Vec<RawEvent> {
    let mut rows: Vec<Value> = Vec::new();
    let mut header_title: Option<String> = None;
    let mut header_cwd: Option<String> = None;

    for line in raw_jsonl.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || !trimmed.starts_with('{') {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        match v.get("type").and_then(|x| x.as_str()).unwrap_or("") {
            "session" => {
                if let Some(cwd) = v
                    .get("cwd")
                    .and_then(|x| x.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    header_cwd = Some(cwd.to_string());
                }
                continue;
            }
            "title" => {
                if let Some(t) = v
                    .get("title")
                    .and_then(|x| x.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    header_title = Some(t.to_string());
                }
                continue;
            }
            "session_info" => {
                if let Some(t) = v
                    .get("name")
                    .or_else(|| v.get("title"))
                    .and_then(|x| x.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    header_title = Some(t.to_string());
                }
                continue;
            }
            "model_usage" => {
                // Background auxiliary calls in omp (e.g. composer-prediction); not part of chat.
                continue;
            }
            _ => {}
        }
        rows.push(v);
    }

    // Pi/OMP transcripts form an append-only tree via `id` and `parentId`.
    // Walk backwards from the latest active leaf to root so abandoned `/tree` branches are excluded.
    let mut by_id: HashMap<String, usize> = HashMap::new();
    let mut leaf_idx: Option<usize> = None;
    let mut fallback_leaf_idx: Option<usize> = None;

    for (idx, v) in rows.iter().enumerate() {
        if let Some(id) = v
            .get("id")
            .and_then(|x| x.as_str())
            .filter(|s| !s.is_empty())
        {
            by_id.insert(id.to_string(), idx);
            fallback_leaf_idx = Some(idx);
            let rtype = v.get("type").and_then(|x| x.as_str()).unwrap_or("");
            if matches!(
                rtype,
                "message"
                    | "compaction"
                    | "branch_summary"
                    | "model_change"
                    | "thinking_level_change"
                    | "title_change"
            ) {
                leaf_idx = Some(idx);
            }
        }
    }

    let ordered_indices: Vec<usize> = if let Some(start_leaf) = leaf_idx.or(fallback_leaf_idx) {
        let mut chain: Vec<usize> = Vec::new();
        let mut visited: HashSet<usize> = HashSet::new();
        let mut cur = Some(start_leaf);
        while let Some(idx) = cur {
            if !visited.insert(idx) {
                break;
            }
            chain.push(idx);
            let parent_id = rows[idx]
                .get("parentId")
                .and_then(|x| x.as_str())
                .filter(|s| !s.is_empty());
            cur = parent_id.and_then(|pid| by_id.get(pid).copied());
        }
        chain.reverse();
        chain
    } else {
        (0..rows.len()).collect()
    };

    let mut events = Vec::new();
    if let Some(cwd) = header_cwd {
        events.push(RawEvent::Cwd(cwd));
    }
    if let Some(t) = header_title {
        events.push(RawEvent::Title(t));
    }

    let mut seen_tool_ids: HashSet<String> = HashSet::new();

    for idx in ordered_indices {
        let v = &rows[idx];
        let rtype = v.get("type").and_then(|x| x.as_str()).unwrap_or("");
        let entry_ts = parse_pi_timestamp(v);

        match rtype {
            "title_change" => {
                if let Some(t) = v
                    .get("title")
                    .and_then(|x| x.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    events.push(RawEvent::Title(t.to_string()));
                }
            }
            "model_change" => {
                if let Some(model) = v
                    .get("model")
                    .or_else(|| v.get("modelId"))
                    .and_then(|x| x.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    events.push(RawEvent::Model(model.to_string()));
                }
            }
            "thinking_level_change" => {
                if let Some(lvl) = v
                    .get("thinkingLevel")
                    .or_else(|| v.get("thinking_level"))
                    .and_then(|x| x.as_str())
                    .and_then(crate::agent_chat::normalize_thinking_level)
                {
                    events.push(RawEvent::ThinkingLevel(lvl.to_string()));
                }
            }
            "message" => {
                let Some(msg) = v.get("message") else {
                    continue;
                };
                let ts_ms = parse_pi_timestamp(msg).or(entry_ts);
                let role = msg.get("role").and_then(|x| x.as_str()).unwrap_or("");

                match role {
                    "user" => {
                        let (mut text, images) = extract_pi_user_content(msg);
                        if text.is_empty() {
                            if let Some(rt) = msg.get("richText").and_then(|x| x.as_array()) {
                                let joined = rt
                                    .iter()
                                    .filter_map(|x| x.as_str())
                                    .collect::<Vec<_>>()
                                    .join("\n");
                                text = clean_user_prompt(&joined);
                            }
                        }
                        if !text.is_empty() || !images.is_empty() {
                            events.push(RawEvent::UserMessage {
                                text,
                                images,
                                ts_ms,
                            });
                        }
                    }
                    "assistant" => {
                        if let Some(model) = msg
                            .get("model")
                            .and_then(|x| x.as_str())
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        {
                            events.push(RawEvent::Model(model.to_string()));
                        }

                        if let Some(usage) = msg.get("usage") {
                            let inp = usage.get("input").and_then(|x| x.as_u64()).unwrap_or(0);
                            let out = usage.get("output").and_then(|x| x.as_u64()).unwrap_or(0);
                            let cache_r = usage
                                .get("cacheRead")
                                .and_then(|x| x.as_u64())
                                .unwrap_or(0);
                            let cache_w = usage
                                .get("cacheWrite")
                                .and_then(|x| x.as_u64())
                                .unwrap_or(0);
                            let ctx = msg
                                .get("contextSnapshot")
                                .and_then(|c| c.get("promptTokens"))
                                .and_then(|x| x.as_u64())
                                .filter(|&n| n > 0)
                                .unwrap_or_else(|| inp.saturating_add(cache_r).saturating_add(cache_w));
                            let total_in = inp.saturating_add(cache_r).saturating_add(cache_w);
                            if ctx > 0 || total_in > 0 || out > 0 {
                                events.push(RawEvent::Usage {
                                    context_tokens: ctx,
                                    input_tokens: total_in,
                                    output_tokens: out,
                                    context_window: None,
                                    plan_label: None,
                                    quota_windows: Vec::new(),
                                    is_cumulative: false,
                                });
                            }
                        }

                        if let Some(content) = msg.get("content") {
                            if let Some(s) = content.as_str() {
                                let t = s.trim();
                                if !t.is_empty() {
                                    events.push(RawEvent::AssistantText {
                                        text: t.to_string(),
                                        ts_ms,
                                    });
                                }
                            } else if let Some(blocks) = content.as_array() {
                                for blk in blocks {
                                    let btype =
                                        blk.get("type").and_then(|x| x.as_str()).unwrap_or("");
                                    match btype {
                                        "thinking" => {
                                            if let Some(th) = blk
                                                .get("thinking")
                                                .or_else(|| blk.get("text"))
                                                .and_then(|x| x.as_str())
                                                .map(str::trim)
                                                .filter(|s| !s.is_empty())
                                            {
                                                events.push(RawEvent::AssistantThinking {
                                                    text: th.to_string(),
                                                    ts_ms,
                                                });
                                            }
                                        }
                                        "text" => {
                                            if let Some(txt) = blk
                                                .get("text")
                                                .and_then(|x| x.as_str())
                                                .map(str::trim)
                                                .filter(|s| !s.is_empty())
                                            {
                                                events.push(RawEvent::AssistantText {
                                                    text: txt.to_string(),
                                                    ts_ms,
                                                });
                                            }
                                        }
                                        "toolCall" | "tool_use" => {
                                            let call_id = blk
                                                .get("id")
                                                .and_then(|x| x.as_str())
                                                .unwrap_or("")
                                                .to_string();
                                            if !call_id.is_empty()
                                                && !seen_tool_ids.insert(call_id.clone())
                                            {
                                                continue;
                                            }
                                            let name = blk
                                                .get("name")
                                                .and_then(|x| x.as_str())
                                                .unwrap_or("tool")
                                                .to_string();
                                            let args_val = match blk
                                                .get("arguments")
                                                .or_else(|| blk.get("input"))
                                            {
                                                Some(Value::String(s)) => {
                                                    serde_json::from_str::<Value>(s)
                                                        .unwrap_or(Value::String(s.clone()))
                                                }
                                                Some(other) => other.clone(),
                                                None => Value::Null,
                                            };
                                            if let Some(mutation) =
                                                extract_task_mutation(&name, &args_val)
                                            {
                                                events.push(RawEvent::TaskUpdate(mutation));
                                            }
                                            let (
                                                category,
                                                mut title,
                                                input_preview,
                                                diff_preview,
                                                images,
                                            ) = classify_tool_call(&name, &args_val);
                                            // Prefer omp's concise `intent` label if title fell back to raw tool name
                                            if title == name {
                                                if let Some(intent) = blk
                                                    .get("intent")
                                                    .and_then(|x| x.as_str())
                                                    .map(str::trim)
                                                    .filter(|s| !s.is_empty())
                                                {
                                                    title = first_line_truncated(intent, 64);
                                                }
                                            }
                                            events.push(RawEvent::ToolCall {
                                                id: call_id,
                                                name,
                                                category,
                                                title,
                                                input_preview,
                                                diff_preview,
                                                images,
                                                ts_ms,
                                            });
                                        }
                                        _ => {}
                                    }
                                }
                            }
                        }
                    }
                    "toolResult" => {
                        let call_id = msg
                            .get("toolCallId")
                            .or_else(|| msg.get("tool_use_id"))
                            .and_then(|x| x.as_str())
                            .map(String::from);
                        let is_error = msg
                            .get("isError")
                            .or_else(|| msg.get("is_error"))
                            .and_then(|x| x.as_bool())
                            .unwrap_or(false);
                        let (mut output_preview, mut images) =
                            extract_pi_tool_result_content(msg.get("content"));
                        if let Some(p) = msg
                            .get("details")
                            .and_then(|d| d.get("resolvedPath"))
                            .and_then(|x| x.as_str())
                            .filter(|p| is_image_extension(p))
                        {
                            if let Some(img) = make_image_ref(p, None) {
                                if !images.iter().any(|i| i.path == img.path) {
                                    images.push(img);
                                }
                            }
                        }
                        if output_preview.len() > 2000 {
                            output_preview = truncate_preview(&output_preview, 2000);
                        }
                        events.push(RawEvent::ToolResult {
                            call_id,
                            output_preview,
                            is_error,
                            images,
                            ts_ms,
                        });
                    }
                    "bashExecution" => {
                        let cmd = msg
                            .get("command")
                            .and_then(|x| x.as_str())
                            .unwrap_or("")
                            .trim();
                        if !cmd.is_empty() {
                            let call_id = format!("pi-bash-{idx}");
                            events.push(RawEvent::ToolCall {
                                id: call_id.clone(),
                                name: "bash".to_string(),
                                category: ToolCategory::Command,
                                title: first_line_truncated(cmd, 64),
                                input_preview: truncate_preview(cmd, 800),
                                diff_preview: None,
                                images: Vec::new(),
                                ts_ms,
                            });
                            let output = msg
                                .get("output")
                                .and_then(|x| x.as_str())
                                .unwrap_or("");
                            let exit_code = msg.get("exitCode").and_then(|x| x.as_i64()).unwrap_or(0);
                            events.push(RawEvent::ToolResult {
                                call_id: Some(call_id),
                                output_preview: truncate_preview(output.trim(), 2000),
                                is_error: exit_code != 0,
                                images: Vec::new(),
                                ts_ms,
                            });
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    events
}

fn parse_pi_timestamp(v: &Value) -> Option<u64> {
    let ts = v.get("timestamp")?;
    if let Some(n) = ts.as_u64() {
        return Some(n);
    }
    if let Some(f) = ts.as_f64() {
        if f > 0.0 {
            return Some(f as u64);
        }
    }
    if let Some(s) = ts.as_str() {
        return parse_iso_ms(s);
    }
    None
}

fn extract_pi_user_content(msg: &Value) -> (String, Vec<AgentImageRef>) {
    let mut parts: Vec<String> = Vec::new();
    let mut images: Vec<AgentImageRef> = Vec::new();
    match msg.get("content") {
        Some(Value::String(s)) => {
            let cleaned = clean_user_prompt(s);
            if !cleaned.is_empty() {
                parts.push(cleaned);
            }
        }
        Some(Value::Array(arr)) => {
            for item in arr {
                let itype = item.get("type").and_then(|x| x.as_str()).unwrap_or("");
                match itype {
                    "text" => {
                        if let Some(t) = item.get("text").and_then(|x| x.as_str()) {
                            let cleaned = clean_user_prompt(t);
                            if !cleaned.is_empty() {
                                parts.push(cleaned);
                            }
                        }
                    }
                    "image" => {
                        if let Some(p) = item
                            .get("path")
                            .or_else(|| item.get("uri"))
                            .and_then(|x| x.as_str())
                        {
                            let mime = item
                                .get("mimeType")
                                .or_else(|| item.get("mime_type"))
                                .and_then(|x| x.as_str())
                                .map(String::from);
                            if let Some(img) = make_image_ref(p, mime) {
                                images.push(img);
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        _ => {}
    }
    (parts.join("\n"), images)
}

fn extract_pi_tool_result_content(content: Option<&Value>) -> (String, Vec<AgentImageRef>) {
    let mut texts: Vec<String> = Vec::new();
    let mut images: Vec<AgentImageRef> = Vec::new();
    match content {
        Some(Value::String(s)) => {
            let t = s.trim();
            if !t.is_empty() {
                texts.push(t.to_string());
            }
        }
        Some(Value::Array(arr)) => {
            for item in arr {
                match item.get("type").and_then(|x| x.as_str()).unwrap_or("") {
                    "text" => {
                        if let Some(t) = item.get("text").and_then(|x| x.as_str()) {
                            let trimmed = t.trim();
                            if !trimmed.is_empty() {
                                texts.push(trimmed.to_string());
                            }
                        }
                    }
                    "image" => {
                        if let Some(p) = item
                            .get("path")
                            .or_else(|| item.get("uri"))
                            .and_then(|x| x.as_str())
                        {
                            let mime = item
                                .get("mimeType")
                                .or_else(|| item.get("mime_type"))
                                .and_then(|x| x.as_str())
                                .map(String::from);
                            if let Some(img) = make_image_ref(p, mime) {
                                images.push(img);
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        _ => {}
    }
    (texts.join("\n"), images)
}

// ============================================================================
// 5. OpenCode Synthetic JSONL & Export Parser (v2 `session_v2` & legacy v1)
// ============================================================================

fn parse_opencode_events(raw_jsonl: &str) -> Vec<RawEvent> {
    let mut events = Vec::new();
    let trimmed_all = raw_jsonl.trim();
    if trimmed_all.is_empty() {
        return events;
    }

    // Fallback: handle single JSON document from `opencode session export <id>` (`{info, messages}`)
    if trimmed_all.starts_with('{') && !trimmed_all.contains("\n{\"type\":\"opencode_") {
        if let Ok(doc) = serde_json::from_str::<Value>(trimmed_all) {
            if doc.get("info").is_some() && doc.get("messages").and_then(|m| m.as_array()).is_some()
            {
                if let Some(info) = doc.get("info") {
                    push_opencode_session_meta(info, &mut events);
                }
                if let Some(msgs) = doc.get("messages").and_then(|m| m.as_array()) {
                    for m in msgs {
                        let info = m.get("info").unwrap_or(&Value::Null);
                        let role = info
                            .get("role")
                            .or_else(|| info.get("type"))
                            .and_then(|x| x.as_str())
                            .unwrap_or("");
                        let ts_ms = info
                            .pointer("/time/created")
                            .and_then(|x| x.as_u64());
                        let parts = m
                            .get("parts")
                            .and_then(|x| x.as_array())
                            .map(|v| v.as_slice())
                            .unwrap_or(&[]);
                        push_opencode_message(role, ts_ms, info, parts, &mut events);
                    }
                }
                return events;
            }
        }
    }

    for line in trimmed_all.lines() {
        let line = line.trim();
        if line.is_empty() || !line.starts_with('{') {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        match v.get("type").and_then(|x| x.as_str()).unwrap_or("") {
            "opencode_session" => {
                push_opencode_session_meta(&v, &mut events);
            }
            "opencode_message" => {
                let role = v.get("role").and_then(|x| x.as_str()).unwrap_or("");
                let ts_ms = v.get("time_created").and_then(|x| x.as_u64());
                let data = v.get("data").unwrap_or(&Value::Null);
                let parts = v
                    .get("parts")
                    .and_then(|x| x.as_array())
                    .map(|arr| arr.as_slice())
                    .unwrap_or(&[]);
                push_opencode_message(role, ts_ms, data, parts, &mut events);
            }
            _ => {}
        }
    }

    events
}

fn format_opencode_mode(raw: &str) -> Option<String> {
    let t = raw.trim();
    if t.is_empty() {
        return None;
    }
    let mut chars = t.chars();
    let first = chars.next()?;
    Some(format!("{}{}", first.to_ascii_uppercase(), chars.as_str()))
}

fn extract_opencode_model_and_variant(val: Option<&Value>) -> (Option<String>, Option<String>) {
    match val {
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            if trimmed.starts_with('{') {
                if let Ok(parsed) = serde_json::from_str::<Value>(trimmed) {
                    return extract_opencode_model_and_variant(Some(&parsed));
                }
            }
            if trimmed.is_empty() {
                (None, None)
            } else {
                (Some(trimmed.to_string()), None)
            }
        }
        Some(Value::Object(map)) => {
            let id = map
                .get("id")
                .or_else(|| map.get("modelID"))
                .and_then(|x| x.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from);
            let variant = map
                .get("variant")
                .and_then(|x| x.as_str())
                .and_then(crate::agent_chat::normalize_thinking_level)
                .map(String::from);
            (id, variant)
        }
        _ => (None, None),
    }
}

fn push_opencode_session_meta(v: &Value, events: &mut Vec<RawEvent>) {
    if let Some(title) = v
        .get("title")
        .and_then(|x| x.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        events.push(RawEvent::Title(title.to_string()));
    }
    if let Some(dir) = v
        .get("directory")
        .and_then(|x| x.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        events.push(RawEvent::Cwd(dir.to_string()));
    }
    let (model, variant) = extract_opencode_model_and_variant(v.get("model"));
    if let Some(m) = model {
        events.push(RawEvent::Model(m));
    }
    if let Some(lvl) = variant {
        events.push(RawEvent::ThinkingLevel(lvl));
    }
    if let Some(mode) = v
        .get("agent")
        .and_then(|x| x.as_str())
        .and_then(format_opencode_mode)
    {
        events.push(RawEvent::ModeLabel(mode));
    }
    if let Some(cost) = v.get("cost").and_then(|x| x.as_f64()).filter(|&c| c > 0.0001) {
        events.push(RawEvent::CostLabel(format!("${cost:.2}")));
    }
    if let Some(todos) = v.get("todos").and_then(|x| x.as_array()) {
        let items: Vec<AgentTaskItem> = todos
            .iter()
            .enumerate()
            .filter_map(|(i, item)| {
                let title = item
                    .get("content")
                    .or_else(|| item.get("title"))
                    .and_then(|x| x.as_str())?
                    .trim()
                    .to_string();
                if title.is_empty() {
                    return None;
                }
                let status = item
                    .get("status")
                    .and_then(|x| x.as_str())
                    .map(parse_task_status)
                    .unwrap_or(AgentTaskStatus::Pending);
                Some(AgentTaskItem {
                    id: format!("oc-todo-{}", i + 1),
                    title,
                    active_form: None,
                    status,
                })
            })
            .collect();
        if !items.is_empty() {
            events.push(RawEvent::TaskUpdate(TaskMutation::Replace(items)));
        }
    }
}

fn push_opencode_message(
    role: &str,
    ts_ms: Option<u64>,
    data: &Value,
    parts: &[Value],
    events: &mut Vec<RawEvent>,
) {
    let ts_ms = ts_ms.or_else(|| data.pointer("/time/created").and_then(|x| x.as_u64()));

    match role {
        "user" => {
            let mut texts: Vec<String> = Vec::new();
            let mut images: Vec<AgentImageRef> = Vec::new();

            if let Some(t) = data
                .get("text")
                .and_then(|x| x.as_str())
                .map(clean_user_prompt)
                .filter(|s| !s.is_empty())
            {
                texts.push(t);
            }
            if let Some(files) = data.get("files").and_then(|x| x.as_array()) {
                for f in files {
                    if let Some(p) = f
                        .get("path")
                        .or_else(|| f.get("url"))
                        .or_else(|| f.get("filename"))
                        .and_then(|x| x.as_str())
                    {
                        let mime = f.get("mime").and_then(|x| x.as_str()).map(String::from);
                        if let Some(img) = make_image_ref(p, mime) {
                            images.push(img);
                        }
                    }
                }
            }
            for p in parts {
                match p.get("type").and_then(|x| x.as_str()).unwrap_or("") {
                    "text" => {
                        if p.get("synthetic").and_then(|b| b.as_bool()) == Some(true)
                            || p.get("ignored").and_then(|b| b.as_bool()) == Some(true)
                        {
                            continue;
                        }
                        if let Some(t) = p
                            .get("text")
                            .and_then(|x| x.as_str())
                            .map(clean_user_prompt)
                            .filter(|s| !s.is_empty())
                        {
                            if !texts.contains(&t) {
                                texts.push(t);
                            }
                        }
                    }
                    "file" => {
                        if let Some(path) = p
                            .get("url")
                            .or_else(|| p.get("path"))
                            .or_else(|| p.get("filename"))
                            .and_then(|x| x.as_str())
                        {
                            let mime = p.get("mime").and_then(|x| x.as_str()).map(String::from);
                            if let Some(img) = make_image_ref(path, mime) {
                                if !images.iter().any(|i| i.path == img.path) {
                                    images.push(img);
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }

            if !texts.is_empty() || !images.is_empty() {
                events.push(RawEvent::UserMessage {
                    text: texts.join("\n"),
                    images,
                    ts_ms,
                });
            }
        }
        "assistant" => {
            let (model_id, variant) = extract_opencode_model_and_variant(
                data.get("model").or_else(|| data.get("modelID")),
            );
            if let Some(m) = model_id {
                events.push(RawEvent::Model(m));
            }
            if let Some(lvl) = variant {
                events.push(RawEvent::ThinkingLevel(lvl));
            }
            if let Some(mode) = data
                .get("agent")
                .and_then(|x| x.as_str())
                .and_then(format_opencode_mode)
            {
                events.push(RawEvent::ModeLabel(mode));
            }
            if let Some(tokens) = data.get("tokens") {
                let inp = tokens.get("input").and_then(|x| x.as_u64()).unwrap_or(0);
                let out = tokens.get("output").and_then(|x| x.as_u64()).unwrap_or(0);
                let cache_r = tokens
                    .pointer("/cache/read")
                    .and_then(|x| x.as_u64())
                    .unwrap_or(0);
                let cache_w = tokens
                    .pointer("/cache/write")
                    .and_then(|x| x.as_u64())
                    .unwrap_or(0);
                let ctx = inp.saturating_add(cache_r).saturating_add(cache_w);
                if ctx > 0 || out > 0 {
                    events.push(RawEvent::Usage {
                        context_tokens: ctx,
                        input_tokens: ctx,
                        output_tokens: out,
                        context_window: None,
                        plan_label: None,
                        quota_windows: Vec::new(),
                        is_cumulative: false,
                    });
                }
            }

            for (p_idx, part) in parts.iter().enumerate() {
                let ptype = part.get("type").and_then(|x| x.as_str()).unwrap_or("");
                let part_ts = part
                    .pointer("/time/created")
                    .or_else(|| part.pointer("/time/start"))
                    .and_then(|x| x.as_u64())
                    .or(ts_ms);
                match ptype {
                    "reasoning" => {
                        if let Some(th) = part
                            .get("text")
                            .and_then(|x| x.as_str())
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        {
                            events.push(RawEvent::AssistantThinking {
                                text: th.to_string(),
                                ts_ms: part_ts,
                            });
                        }
                    }
                    "text" => {
                        if part.get("ignored").and_then(|b| b.as_bool()) == Some(true) {
                            continue;
                        }
                        if let Some(txt) = part
                            .get("text")
                            .and_then(|x| x.as_str())
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        {
                            events.push(RawEvent::AssistantText {
                                text: txt.to_string(),
                                ts_ms: part_ts,
                            });
                        }
                    }
                    "tool" => {
                        let name = part
                            .get("name")
                            .or_else(|| part.get("tool"))
                            .and_then(|x| x.as_str())
                            .unwrap_or("tool")
                            .to_string();
                        let call_id = part
                            .get("id")
                            .or_else(|| part.get("callID"))
                            .and_then(|x| x.as_str())
                            .map(String::from)
                            .unwrap_or_else(|| format!("oc-tool-{p_idx}"));
                        let state = part.get("state").unwrap_or(&Value::Null);
                        let input = state.get("input").unwrap_or(&Value::Null);
                        if let Some(mutation) = extract_task_mutation(&name, input) {
                            events.push(RawEvent::TaskUpdate(mutation));
                        }
                        let (category, title, input_preview, diff_preview, images) =
                            classify_tool_call(&name, input);
                        events.push(RawEvent::ToolCall {
                            id: call_id.clone(),
                            name,
                            category,
                            title,
                            input_preview,
                            diff_preview,
                            images,
                            ts_ms: part_ts,
                        });

                        let status = state
                            .get("status")
                            .and_then(|x| x.as_str())
                            .unwrap_or("");
                        if matches!(status, "completed" | "error") {
                            let is_error = status == "error";
                            let (mut out_text, out_images) = if is_error {
                                let err_s = state
                                    .get("error")
                                    .and_then(|x| x.as_str())
                                    .unwrap_or("")
                                    .trim()
                                    .to_string();
                                (err_s, Vec::new())
                            } else {
                                extract_pi_tool_result_content(
                                    state.get("content").or_else(|| state.get("output")),
                                )
                            };
                            if out_text.len() > 2000 {
                                out_text = truncate_preview(&out_text, 2000);
                            }
                            let done_ts = part
                                .pointer("/time/completed")
                                .or_else(|| state.pointer("/time/end"))
                                .and_then(|x| x.as_u64())
                                .or(part_ts);
                            events.push(RawEvent::ToolResult {
                                call_id: Some(call_id),
                                output_preview: out_text,
                                is_error,
                                images: out_images,
                                ts_ms: done_ts,
                            });
                        }
                    }
                    _ => {}
                }
            }
        }
        _ => {}
    }
}

// ============================================================================
// 6. Hermes Agent Synthetic JSONL Parser (SQLite `state.db`)
// ============================================================================

fn parse_hermes_json_field(val: Option<&Value>) -> Option<Value> {
    match val? {
        Value::Null => None,
        Value::String(s) => {
            let t = s.trim();
            if t.is_empty() {
                None
            } else {
                serde_json::from_str::<Value>(t).ok()
            }
        }
        other => Some(other.clone()),
    }
}

fn format_hermes_tool_result(tool_name: &str, raw_content: &str) -> (String, bool, Option<String>, Option<Vec<AgentTaskItem>>) {
    let trimmed = raw_content.trim();
    if trimmed.is_empty() {
        return (String::new(), false, None, None);
    }

    if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(trimmed) {
        let exit_nonzero = map
            .get("exit_code")
            .or_else(|| map.get("returncode"))
            .and_then(|v| v.as_i64())
            .is_some_and(|c| c != 0);
        let explicit_fail = map.get("success").and_then(|v| v.as_bool()) == Some(false);
        let err_str = map
            .get("error")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from);
        let is_error = exit_nonzero || explicit_fail || err_str.is_some();

        let diff_preview = map
            .get("diff")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| truncate_preview(s, 3000));

        let todos = if tool_name.eq_ignore_ascii_case("todo") {
            map.get("todos").and_then(|v| v.as_array()).map(|arr| {
                arr.iter()
                    .enumerate()
                    .filter_map(|(i, item)| {
                        let title = item
                            .get("content")
                            .or_else(|| item.get("title"))
                            .and_then(|x| x.as_str())?
                            .trim()
                            .to_string();
                        if title.is_empty() {
                            return None;
                        }
                        let id = item
                            .get("id")
                            .and_then(|x| x.as_str())
                            .map(String::from)
                            .unwrap_or_else(|| format!("hermes-todo-{}", i + 1));
                        let status = item
                            .get("status")
                            .and_then(|x| x.as_str())
                            .map(parse_task_status)
                            .unwrap_or(AgentTaskStatus::Pending);
                        Some(AgentTaskItem {
                            id,
                            title,
                            active_form: None,
                            status,
                        })
                    })
                    .collect::<Vec<_>>()
            })
        } else {
            None
        };

        let out_text = if let Some(err) = err_str {
            err
        } else if let Some(out) = map.get("output").and_then(|v| v.as_str()) {
            out.trim().to_string()
        } else if let Some(c) = map.get("content").and_then(|v| v.as_str()) {
            c.trim().to_string()
        } else if let Some(m) = map.get("matches_text").and_then(|v| v.as_str()) {
            m.trim().to_string()
        } else if let Some(resp) = map.get("user_response").and_then(|v| v.as_str()) {
            let q = map.get("question").and_then(|v| v.as_str()).unwrap_or("").trim();
            if resp.trim().is_empty() {
                q.to_string()
            } else if q.is_empty() {
                resp.trim().to_string()
            } else {
                format!("{q}\n→ {}", resp.trim())
            }
        } else if let Some(path) = map.get("resolved_path").and_then(|v| v.as_str()) {
            let bytes = map.get("bytes_written").and_then(|v| v.as_u64());
            match bytes {
                Some(b) => format!("Wrote {b} bytes to {path}"),
                None => path.to_string(),
            }
        } else if let Some(ref d) = diff_preview {
            d.clone()
        } else if let Some(files) = map.get("files").and_then(|v| v.as_array()) {
            let list: Vec<&str> = files.iter().filter_map(|x| x.as_str()).take(30).collect();
            list.join("\n")
        } else if let Some(msg) = map.get("message").and_then(|v| v.as_str()) {
            msg.trim().to_string()
        } else {
            trimmed.to_string()
        };

        return (truncate_preview(&out_text, 2000), is_error, diff_preview, todos);
    }

    (truncate_preview(trimmed, 2000), false, None, None)
}

fn parse_hermes_events(raw_jsonl: &str) -> Vec<RawEvent> {
    let mut events = Vec::new();
    let trimmed_all = raw_jsonl.trim();
    if trimmed_all.is_empty() {
        return events;
    }

    let mut rows: Vec<Value> = Vec::new();
    for line in trimmed_all.lines() {
        let line = line.trim();
        if line.is_empty() || !line.starts_with('{') {
            continue;
        }
        if let Ok(v) = serde_json::from_str::<Value>(line) {
            rows.push(v);
        }
    }

    // Pre-index unified diffs from `tool` results (e.g. Hermes `patch` tool returns `{"success":true,"diff":"..."}`)
    // so the corresponding `ToolCall` immediately gets `diff_preview`.
    let mut tool_result_diffs: HashMap<String, String> = HashMap::new();
    for v in &rows {
        if v.get("type").and_then(|x| x.as_str()) != Some("hermes_message") {
            continue;
        }
        if v.get("role").and_then(|x| x.as_str()) != Some("tool") {
            continue;
        }
        let Some(cid) = v.get("tool_call_id").and_then(|x| x.as_str()) else {
            continue;
        };
        let raw_content = v.get("content").and_then(|x| x.as_str()).unwrap_or("");
        if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(raw_content.trim()) {
            if let Some(diff) = map
                .get("diff")
                .and_then(|x| x.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                tool_result_diffs.insert(cid.to_string(), truncate_preview(diff, 3000));
            }
        }
    }

    for v in &rows {
        match v.get("type").and_then(|x| x.as_str()).unwrap_or("") {
            "hermes_session" => {
                let model_cfg = parse_hermes_json_field(v.get("model_config"));
                if let Some(title) = v
                    .get("title")
                    .or_else(|| v.get("display_name"))
                    .and_then(|x| x.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    events.push(RawEvent::Title(title.to_string()));
                }
                let cwd = v
                    .get("cwd")
                    .and_then(|x| x.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .or_else(|| {
                        model_cfg
                            .as_ref()
                            .and_then(|mc| mc.get("cwd"))
                            .and_then(|x| x.as_str())
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                    });
                if let Some(c) = cwd {
                    events.push(RawEvent::Cwd(c.to_string()));
                }
                let model = v
                    .get("model")
                    .and_then(|x| x.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .or_else(|| {
                        model_cfg
                            .as_ref()
                            .and_then(|mc| mc.get("model"))
                            .and_then(|x| x.as_str())
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                    });
                if let Some(m) = model {
                    events.push(RawEvent::Model(m.to_string()));
                }
                if let Some(effort) = model_cfg
                    .as_ref()
                    .and_then(|mc| mc.pointer("/reasoning_config/effort"))
                    .and_then(|x| x.as_str())
                    .and_then(crate::agent_chat::normalize_thinking_level)
                {
                    events.push(RawEvent::ThinkingLevel(effort.to_string()));
                }
                let inp = v.get("input_tokens").and_then(|x| x.as_u64()).unwrap_or(0);
                let out = v.get("output_tokens").and_then(|x| x.as_u64()).unwrap_or(0);
                let cache_r = v.get("cache_read_tokens").and_then(|x| x.as_u64()).unwrap_or(0);
                let cache_w = v.get("cache_write_tokens").and_then(|x| x.as_u64()).unwrap_or(0);
                let total_in = inp.saturating_add(cache_r).saturating_add(cache_w);
                if total_in > 0 || out > 0 {
                    events.push(RawEvent::Usage {
                        context_tokens: inp.saturating_add(cache_w),
                        input_tokens: total_in,
                        output_tokens: out,
                        context_window: None,
                        plan_label: None,
                        quota_windows: Vec::new(),
                        is_cumulative: true,
                    });
                }
                let cost = v
                    .get("actual_cost_usd")
                    .and_then(|x| x.as_f64())
                    .filter(|&c| c > 0.0001)
                    .or_else(|| {
                        v.get("estimated_cost_usd")
                            .and_then(|x| x.as_f64())
                            .filter(|&c| c > 0.0001)
                    });
                if let Some(c) = cost {
                    events.push(RawEvent::CostLabel(format!("${c:.2}")));
                }
            }
            "hermes_message" => {
                let role = v.get("role").and_then(|x| x.as_str()).unwrap_or("");
                let ts_ms = v
                    .get("timestamp_ms")
                    .and_then(|x| x.as_u64())
                    .or_else(|| {
                        v.get("timestamp")
                            .and_then(|x| x.as_f64())
                            .filter(|&t| t > 0.0)
                            .map(|t| if t > 1e12 { t as u64 } else { (t * 1000.0) as u64 })
                    });
                let content_str = v.get("content").and_then(|x| x.as_str()).unwrap_or("");

                match role {
                    "user" => {
                        let mut texts: Vec<String> = Vec::new();
                        let mut images: Vec<AgentImageRef> = Vec::new();
                        let trimmed = content_str.trim();
                        if trimmed.starts_with('[') {
                            if let Ok(Value::Array(parts)) = serde_json::from_str::<Value>(trimmed) {
                                for p in &parts {
                                    match p.get("type").and_then(|x| x.as_str()).unwrap_or("") {
                                        "text" => {
                                            if let Some(t) = p
                                                .get("text")
                                                .and_then(|x| x.as_str())
                                                .map(clean_user_prompt)
                                                .filter(|s| !s.is_empty())
                                            {
                                                texts.push(t);
                                            }
                                        }
                                        "image_url" | "image" => {
                                            if let Some(url) = p
                                                .pointer("/image_url/url")
                                                .or_else(|| p.get("path"))
                                                .or_else(|| p.get("url"))
                                                .and_then(|x| x.as_str())
                                            {
                                                if !url.starts_with("data:") {
                                                    if let Some(img) = make_image_ref(url, None) {
                                                        images.push(img);
                                                    }
                                                }
                                            }
                                        }
                                        _ => {}
                                    }
                                }
                            }
                        }
                        if texts.is_empty() && images.is_empty() {
                            let cleaned = clean_user_prompt(content_str);
                            if !cleaned.is_empty() {
                                texts.push(cleaned);
                            }
                        }
                        if !texts.is_empty() || !images.is_empty() {
                            events.push(RawEvent::UserMessage {
                                text: texts.join("\n"),
                                images,
                                ts_ms,
                            });
                        }
                    }
                    "assistant" => {
                        let reasoning = v
                            .get("reasoning")
                            .and_then(|x| x.as_str())
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .or_else(|| {
                                v.get("reasoning_content")
                                    .and_then(|x| x.as_str())
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                            });
                        if let Some(th) = reasoning {
                            events.push(RawEvent::AssistantThinking {
                                text: th.to_string(),
                                ts_ms,
                            });
                        }

                        if !content_str.trim().is_empty() {
                            events.push(RawEvent::AssistantText {
                                text: content_str.trim().to_string(),
                                ts_ms,
                            });
                        }

                        if let Some(Value::Array(tcs)) = parse_hermes_json_field(v.get("tool_calls"))
                        {
                            for (tc_idx, tc) in tcs.iter().enumerate() {
                                let func = tc.get("function").unwrap_or(tc);
                                let name = func
                                    .get("name")
                                    .and_then(|x| x.as_str())
                                    .unwrap_or("tool")
                                    .to_string();
                                let call_id = tc
                                    .get("id")
                                    .or_else(|| tc.get("call_id"))
                                    .and_then(|x| x.as_str())
                                    .map(String::from)
                                    .unwrap_or_else(|| format!("hermes-tc-{tc_idx}"));
                                let input = parse_hermes_json_field(func.get("arguments"))
                                    .unwrap_or_else(|| Value::Object(Default::default()));

                                if let Some(mutation) = extract_task_mutation(&name, &input) {
                                    events.push(RawEvent::TaskUpdate(mutation));
                                }

                                let (category, title, input_preview, mut diff_preview, images) =
                                    classify_tool_call(&name, &input);
                                if diff_preview.is_none() {
                                    if let Some(d) = tool_result_diffs.get(&call_id) {
                                        diff_preview = Some(d.clone());
                                    }
                                }
                                events.push(RawEvent::ToolCall {
                                    id: call_id,
                                    name,
                                    category,
                                    title,
                                    input_preview,
                                    diff_preview,
                                    images,
                                    ts_ms,
                                });
                            }
                        }
                    }
                    "tool" => {
                        let tool_name = v.get("tool_name").and_then(|x| x.as_str()).unwrap_or("");
                        let call_id = v
                            .get("tool_call_id")
                            .and_then(|x| x.as_str())
                            .map(String::from);
                        let (out_text, is_error, _diff, maybe_todos) =
                            format_hermes_tool_result(tool_name, content_str);
                        if let Some(items) = maybe_todos {
                            if !items.is_empty() {
                                events.push(RawEvent::TaskUpdate(TaskMutation::Replace(items)));
                            }
                        }
                        events.push(RawEvent::ToolResult {
                            call_id,
                            output_preview: out_text,
                            is_error,
                            images: Vec::new(),
                            ts_ms,
                        });
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    events
}

// ============================================================================
// Tool Classification & Image Extraction
// ============================================================================

fn parse_task_status(raw: &str) -> AgentTaskStatus {
    match raw.trim().to_ascii_lowercase().as_str() {
        "in_progress" | "in-progress" | "running" | "active" => AgentTaskStatus::InProgress,
        "done" | "completed" | "complete" | "finished" => AgentTaskStatus::Done,
        "skipped" | "cancelled" | "canceled" => AgentTaskStatus::Skipped,
        "failed" | "error" => AgentTaskStatus::Failed,
        _ => AgentTaskStatus::Pending,
    }
}

fn parse_json_array_or_str(val: Option<&Value>) -> Option<Vec<Value>> {
    match val? {
        Value::Array(arr) => Some(arr.clone()),
        Value::String(s) => serde_json::from_str::<Vec<Value>>(s).ok(),
        _ => None,
    }
}

fn extract_task_mutation(name: &str, input: &Value) -> Option<TaskMutation> {
    let low = name.trim().to_ascii_lowercase();
    match low.as_str() {
        "update_steps" => {
            let arr = parse_json_array_or_str(input.get("steps"))?;
            let items: Vec<AgentTaskItem> = arr
                .iter()
                .enumerate()
                .filter_map(|(i, item)| {
                    let title = item
                        .get("title")
                        .or_else(|| item.get("step"))
                        .or_else(|| item.get("content"))
                        .and_then(|v| v.as_str())?
                        .trim()
                        .to_string();
                    if title.is_empty() {
                        return None;
                    }
                    let status = item
                        .get("status")
                        .and_then(|v| v.as_str())
                        .map(parse_task_status)
                        .unwrap_or(AgentTaskStatus::Pending);
                    Some(AgentTaskItem {
                        id: format!("step-{}", i + 1),
                        title,
                        active_form: None,
                        status,
                    })
                })
                .collect();
            Some(TaskMutation::Replace(items))
        }
        "update_plan" => {
            let arr = parse_json_array_or_str(input.get("plan"))?;
            let items: Vec<AgentTaskItem> = arr
                .iter()
                .enumerate()
                .filter_map(|(i, item)| {
                    let title = item
                        .get("step")
                        .or_else(|| item.get("title"))
                        .or_else(|| item.get("content"))
                        .and_then(|v| v.as_str())?
                        .trim()
                        .to_string();
                    if title.is_empty() {
                        return None;
                    }
                    let status = item
                        .get("status")
                        .and_then(|v| v.as_str())
                        .map(parse_task_status)
                        .unwrap_or(AgentTaskStatus::Pending);
                    Some(AgentTaskItem {
                        id: format!("plan-{}", i + 1),
                        title,
                        active_form: None,
                        status,
                    })
                })
                .collect();
            Some(TaskMutation::Replace(items))
        }
        "todowrite" | "todo_write" | "todo" => {
            let arr = parse_json_array_or_str(input.get("todos"))?;
            let items: Vec<AgentTaskItem> = arr
                .iter()
                .enumerate()
                .filter_map(|(i, item)| {
                    let title = item
                        .get("content")
                        .or_else(|| item.get("title"))
                        .or_else(|| item.get("subject"))
                        .and_then(|v| v.as_str())?
                        .trim()
                        .to_string();
                    if title.is_empty() {
                        return None;
                    }
                    let id = item
                        .get("id")
                        .and_then(|v| v.as_str())
                        .map(String::from)
                        .unwrap_or_else(|| format!("todo-{}", i + 1));
                    let active_form = item
                        .get("activeForm")
                        .or_else(|| item.get("active_form"))
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(String::from);
                    let status = item
                        .get("status")
                        .and_then(|v| v.as_str())
                        .map(parse_task_status)
                        .unwrap_or(AgentTaskStatus::Pending);
                    Some(AgentTaskItem {
                        id,
                        title,
                        active_form,
                        status,
                    })
                })
                .collect();
            Some(TaskMutation::Replace(items))
        }
        "taskcreate" | "task_create" => {
            let title = input
                .get("subject")
                .or_else(|| input.get("title"))
                .or_else(|| input.get("content"))
                .and_then(|v| v.as_str())?
                .trim()
                .to_string();
            if title.is_empty() {
                return None;
            }
            let active_form = input
                .get("activeForm")
                .or_else(|| input.get("active_form"))
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from);
            Some(TaskMutation::Create { title, active_form })
        }
        "taskupdate" | "task_update" => {
            let id = input
                .get("taskId")
                .or_else(|| input.get("task_id"))
                .or_else(|| input.get("id"))
                .and_then(|v| {
                    v.as_str()
                        .map(String::from)
                        .or_else(|| v.as_u64().map(|n| n.to_string()))
                })?;
            let status_raw = input.get("status").and_then(|v| v.as_str());
            let deleted = status_raw
                .is_some_and(|s| s.eq_ignore_ascii_case("deleted") || s.eq_ignore_ascii_case("delete"));
            let status = if deleted {
                None
            } else {
                status_raw.map(parse_task_status)
            };
            let title = input
                .get("subject")
                .or_else(|| input.get("title"))
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from);
            let active_form = input
                .get("activeForm")
                .or_else(|| input.get("active_form"))
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from);
            Some(TaskMutation::Update {
                id,
                status,
                title,
                active_form,
                deleted,
            })
        }
        _ => None,
    }
}

fn classify_tool_call(
    name: &str,
    input: &Value,
) -> (ToolCategory, String, String, Option<String>, Vec<AgentImageRef>) {
    let low = name.trim().to_ascii_lowercase();
    let mut images = Vec::new();

    // Extract common path/command fields across Claude, Codex, and agy
    let path_str = input
        .get("file_path")
        .or_else(|| input.get("Path"))
        .or_else(|| input.get("path"))
        .or_else(|| input.get("TargetFile"))
        .or_else(|| input.get("AbsolutePath"))
        .or_else(|| input.get("image_path"))
        .or_else(|| input.get("image_url"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let cmd_str = input
        .get("command")
        .or_else(|| input.get("CommandLine"))
        .or_else(|| input.get("cmd"))
        .or_else(|| input.get("code"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let query_str = input
        .get("pattern")
        .or_else(|| input.get("query"))
        .or_else(|| input.get("Query"))
        .or_else(|| input.get("url"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());

    if let Some(p) = path_str {
        if is_image_extension(p) {
            if let Some(img) = make_image_ref(p, None) {
                images.push(img);
            }
        }
    }

    let category = if low == "bash"
        || low == "shell"
        || low == "shell_command"
        || low == "exec_command"
        || low == "run_command"
        || low == "terminal"
        || low == "local_shell"
        || low == "execute_code"
        || low == "process"
    {
        ToolCategory::Command
    } else if low == "read" || low == "read_file" || low == "view_file" || low == "cat" {
        if path_str.is_some_and(is_image_extension) {
            ToolCategory::ReadImage
        } else {
            ToolCategory::ReadFile
        }
    } else if low == "edit"
        || low == "write"
        || low == "multiedit"
        || low == "notebookedit"
        || low == "write_file"
        || low == "edit_file"
        || low == "patch"
        || low == "apply_patch"
        || low == "write_to_file"
        || low == "replace_file_content"
        || low == "multi_replace_file_content"
    {
        ToolCategory::WriteFile
    } else if low == "grep"
        || low == "glob"
        || low == "find"
        || low == "ls"
        || low == "find_by_name"
        || low == "grep_search"
        || low == "list_dir"
        || low == "search_files"
        || low == "session_search"
        || low == "tool_search"
    {
        ToolCategory::Search
    } else if low == "websearch"
        || low == "webfetch"
        || low == "search_web"
        || low == "read_url_content"
        || low.starts_with("browser_")
        || low.starts_with("web_")
    {
        ToolCategory::Web
    } else if low == "agent" || low == "task" || low == "invoke_subagent" || low == "delegate_task" {
        ToolCategory::Subagent
    } else if low == "vision_analyze" || low.contains("screenshot") || low.contains("image") {
        ToolCategory::ReadImage
    } else {
        ToolCategory::Other
    };

    let title = match category {
        ToolCategory::Command => {
            if let Some(desc) = input
                .get("description")
                .or_else(|| input.get("toolSummary"))
                .or_else(|| input.get("i"))
                .and_then(|v| v.as_str())
                .filter(|s| !s.trim().is_empty())
            {
                desc.trim().to_string()
            } else if let Some(cmd) = cmd_str {
                first_line_truncated(cmd, 64)
            } else {
                name.to_string()
            }
        }
        ToolCategory::ReadFile | ToolCategory::WriteFile | ToolCategory::ReadImage => {
            if let Some(p) = path_str {
                short_filename(p)
            } else {
                name.to_string()
            }
        }
        ToolCategory::Search | ToolCategory::Web => {
            if let Some(q) = query_str {
                format!("{name}: {}", first_line_truncated(q, 52))
            } else {
                name.to_string()
            }
        }
        ToolCategory::Subagent => input
            .get("description")
            .or_else(|| input.get("Role"))
            .and_then(|v| v.as_str())
            .map(|s| first_line_truncated(s, 56))
            .unwrap_or_else(|| name.to_string()),
        ToolCategory::Other => {
            if let Some(p) = path_str {
                format!("{name} · {}", short_filename(p))
            } else if let Some(q) = query_str {
                format!("{name} · {}", first_line_truncated(q, 48))
            } else {
                name.to_string()
            }
        }
    };

    let input_preview = if let Some(cmd) = cmd_str {
        truncate_preview(cmd, 800)
    } else if let Some(p) = path_str {
        p.to_string()
    } else if let Some(q) = query_str {
        truncate_preview(q, 400)
    } else if input.is_null() {
        String::new()
    } else {
        truncate_preview(&input.to_string(), 600)
    };

    let diff_preview = if category == ToolCategory::WriteFile {
        extract_diff_preview(input)
    } else {
        None
    };

    (category, title, input_preview, diff_preview, images)
}

fn extract_diff_preview(input: &Value) -> Option<String> {
    let mut lines: Vec<String> = Vec::new();
    let push_pair = |old: &str, new: &str, out: &mut Vec<String>| {
        for l in old.lines().take(12) {
            out.push(format!("- {l}"));
        }
        for l in new.lines().take(12) {
            out.push(format!("+ {l}"));
        }
    };

    // Claude `Edit` (`old_string`/`new_string`), `pi`/`omp` `edit` (`oldText`/`newText`),
    // OpenCode `edit` (`oldString`/`newString`), or `agy` `edit_file` (`Target`/`Replacement`)
    if let (Some(old), Some(new)) = (
        input
            .get("old_string")
            .or_else(|| input.get("oldText"))
            .or_else(|| input.get("oldString"))
            .or_else(|| input.get("Target"))
            .or_else(|| input.get("TargetContent"))
            .and_then(|v| v.as_str()),
        input
            .get("new_string")
            .or_else(|| input.get("newText"))
            .or_else(|| input.get("newString"))
            .or_else(|| input.get("Replacement"))
            .or_else(|| input.get("ReplacementContent"))
            .and_then(|v| v.as_str()),
    ) {
        push_pair(old, new, &mut lines);
    } else if let Some(edits) = input
        .get("Edits")
        .or_else(|| input.get("edits"))
        .and_then(|v| v.as_array())
    {
        for ed in edits.iter().take(4) {
            let old = ed
                .get("Target")
                .or_else(|| ed.get("old_string"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let new = ed
                .get("Replacement")
                .or_else(|| ed.get("new_string"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if !old.is_empty() || !new.is_empty() {
                if !lines.is_empty() {
                    lines.push("@@".to_string());
                }
                push_pair(old, new, &mut lines);
            }
        }
    } else if let Some(patch) = input
        .get("patch")
        .or_else(|| input.get("input"))
        .and_then(|v| v.as_str())
        .filter(|s| s.contains("\n+") || s.contains("\n-") || s.starts_with("*** Begin Patch"))
    {
        for l in patch.lines().take(28) {
            lines.push(l.to_string());
        }
    } else if let Some(content) = input
        .get("content")
        .or_else(|| input.get("Content"))
        .and_then(|v| v.as_str())
    {
        for l in content.lines().take(16) {
            lines.push(format!("+ {l}"));
        }
    }

    if lines.is_empty() {
        None
    } else {
        Some(truncate_preview(&lines.join("\n"), 1800))
    }
}

fn make_image_ref(raw: &str, mime_type: Option<String>) -> Option<AgentImageRef> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let path = if let Some(url) = extract_http_url(trimmed) {
        url
    } else if trimmed.to_ascii_lowercase().starts_with("http://")
        || trimmed.to_ascii_lowercase().starts_with("https://")
    {
        return None;
    } else if trimmed.starts_with("file://") {
        decode_file_url_to_path(trimmed)?
    } else {
        trimmed.to_string()
    };
    if !is_image_extension(&path) && !mime_type.as_deref().is_some_and(|m| m.starts_with("image/")) {
        return None;
    }
    let filename = short_filename(&path);
    Some(AgentImageRef {
        path,
        filename,
        mime_type,
    })
}

fn clean_markdown_link_target(raw: &str) -> &str {
    let trimmed = raw.trim();
    let unwrapped = trimmed
        .strip_prefix('<')
        .and_then(|s| s.strip_suffix('>'))
        .unwrap_or(trimmed);
    // Optional Markdown title after whitespace (e.g., `path.png "title"`), only if no unencoded space in file path
    if let Some((before, after)) = unwrapped.split_once(" \"") {
        if after.ends_with('"') {
            return before.trim();
        }
    }
    unwrapped.trim()
}

/// Extract deduplicated raster image references from Markdown text — matching:
/// - Markdown images `![alt](target)`
/// - Markdown image links `[label](file:///.../img.png)` or `[label](/path/img.png)` or `[label](https://.../img.png)`
/// - Raw whitespace-delimited image paths/URLs (`/path/a.png`, `~/a.jpg`, `file:///a.webp`)
pub fn extract_image_refs_from_markdown(text: &str) -> Vec<AgentImageRef> {
    let mut out = Vec::new();
    let mut visible_lines: Vec<&str> = Vec::new();
    let mut in_code_fence = false;
    for line in text.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") {
            in_code_fence = !in_code_fence;
            continue;
        }
        if !in_code_fence {
            visible_lines.push(line);
        }
    }

    // Pass 1: Markdown links & images `[label](target)` / `![alt](target)`
    for line in &visible_lines {
        let bytes = line.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'[' {
                if let Some(close_br) = line[i + 1..].find("](") {
                    let target_start = i + 1 + close_br + 2;
                    // Find matching `)` (allowing one level of balanced parens inside paths)
                    let mut depth = 1usize;
                    let mut j = target_start;
                    while j < bytes.len() && depth > 0 {
                        match bytes[j] {
                            b'(' => depth += 1,
                            b')' => depth -= 1,
                            b'\n' | b'\r' => break,
                            _ => {}
                        }
                        if depth > 0 {
                            j += 1;
                        }
                    }
                    if depth == 0 && j > target_start {
                        let raw_target = clean_markdown_link_target(&line[target_start..j]);
                        if !raw_target.is_empty() {
                            let unwrapped_http = extract_http_url(raw_target);
                            let decoded_opt = decode_file_url_to_path(raw_target);
                            let is_img = if let Some(ref url) = unwrapped_http {
                                is_image_extension(url)
                            } else if raw_target.to_ascii_lowercase().starts_with("http://")
                                || raw_target.to_ascii_lowercase().starts_with("https://")
                            {
                                false
                            } else {
                                is_image_url(raw_target)
                                    || is_image_extension(raw_target)
                                    || decoded_opt.as_deref().is_some_and(is_image_extension)
                            };
                            if is_img {
                                if let Some(img) = make_image_ref(raw_target, None) {
                                    out.push(img);
                                }
                            }
                        }
                        i = j + 1;
                        continue;
                    }
                }
            }
            let ch = line[i..].chars().next().unwrap();
            i += ch.len_utf8();
        }
    }

    // Pass 2: Raw whitespace-delimited paths/URLs
    for line in &visible_lines {
        for tok in line.split_whitespace() {
            let cleaned = tok.trim_matches(|c| {
                matches!(c, '(' | ')' | '[' | ']' | '<' | '>' | '"' | '\'' | '`' | ',' | ';')
            });
            let is_valid_tok = if let Some(url) = extract_http_url(cleaned) {
                is_image_extension(&url)
            } else if cleaned.to_ascii_lowercase().starts_with("http://")
                || cleaned.to_ascii_lowercase().starts_with("https://")
            {
                false
            } else {
                (cleaned.starts_with('/')
                    || cleaned.starts_with("~/")
                    || cleaned.starts_with("file://"))
                    && is_image_extension(cleaned)
            };
            if is_valid_tok {
                if let Some(img) = make_image_ref(cleaned, None) {
                    out.push(img);
                }
            }
        }
    }
    dedup_images(out)
}

fn extract_image_refs_from_text(text: &str) -> Vec<AgentImageRef> {
    extract_image_refs_from_markdown(text)
}

fn dedup_images(imgs: Vec<AgentImageRef>) -> Vec<AgentImageRef> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for img in imgs {
        if seen.insert(img.path.clone()) {
            out.push(img);
        }
    }
    out
}

// ============================================================================
// Turn Builder & Timeline Step Grouper
// ============================================================================

struct DraftTurn {
    id: String,
    user_text: String,
    user_images: Vec<AgentImageRef>,
    started_at_ms: Option<u64>,
    finished_at_ms: Option<u64>,
    items: Vec<DraftItem>,
    tool_index_by_id: HashMap<String, usize>,
}

enum DraftItem {
    Text { text: String },
    Thinking { text: String },
    Tool { call: AgentToolCall, images: Vec<AgentImageRef>, finished_ms: Option<u64> },
}

fn build_snapshot(
    agent: AgentKind,
    session_id: &str,
    session_path: &str,
    fallback_title: &str,
    events: Vec<RawEvent>,
    file_bytes: u64,
    is_working: bool,
) -> AgentConversationSnapshot {
    let mut explicit_title: Option<String> = None;
    let mut model: Option<String> = None;
    let mut last_orchestrator_turn_idx: Option<usize> = None;
    let mut cwd: Option<String> = None;
    let mut drafts: Vec<DraftTurn> = Vec::new();
    let mut tasks: Vec<AgentTaskItem> = Vec::new();
    let mut tasks_turn_idx: usize = 0;
    let mut next_created_task_id: usize = 1;
    let mut usage = AgentUsageSummary::default();

    for ev in events {
        match ev {
            RawEvent::Title(t) => explicit_title = Some(t),
            RawEvent::Model(m) => model = Some(m),
            RawEvent::OrchestratorDetected => last_orchestrator_turn_idx = Some(drafts.len()),
            RawEvent::ThinkingLevel(lvl) => usage.thinking_level = Some(lvl),
            RawEvent::ModeLabel(mode) => usage.mode_label = Some(mode),
            RawEvent::CostLabel(cost) => usage.cost_label = Some(cost),
            RawEvent::Cwd(c) => cwd = Some(c),
            RawEvent::Usage {
                context_tokens,
                input_tokens,
                output_tokens,
                context_window,
                plan_label,
                quota_windows,
                is_cumulative,
            } => {
                if context_tokens > 0 {
                    usage.context_tokens = context_tokens;
                }
                if is_cumulative {
                    usage.total_input_tokens = usage.total_input_tokens.max(input_tokens);
                    usage.total_output_tokens = usage.total_output_tokens.max(output_tokens);
                } else {
                    usage.total_input_tokens = usage.total_input_tokens.saturating_add(input_tokens);
                    usage.total_output_tokens = usage.total_output_tokens.saturating_add(output_tokens);
                }
                if context_window.is_some() {
                    usage.context_window = context_window;
                }
                if plan_label.is_some() {
                    usage.plan_label = plan_label;
                }
                if !quota_windows.is_empty() {
                    usage.quota_windows = quota_windows;
                }
            }
            RawEvent::TaskUpdate(tm) => {
                tasks_turn_idx = drafts.len();
                match tm {
                    TaskMutation::Replace(items) => {
                        tasks = items;
                    }
                    TaskMutation::Create { title, active_form } => {
                        let id = next_created_task_id.to_string();
                        next_created_task_id += 1;
                        tasks.push(AgentTaskItem {
                            id,
                            title,
                            active_form,
                            status: AgentTaskStatus::Pending,
                        });
                    }
                    TaskMutation::Update {
                        id,
                        status,
                        title,
                        active_form,
                        deleted,
                    } => {
                        if deleted {
                            tasks.retain(|t| t.id != id);
                        } else if let Some(t) = tasks.iter_mut().find(|t| t.id == id) {
                            if let Some(st) = status {
                                t.status = st;
                            }
                            if let Some(ti) = title {
                                t.title = ti;
                            }
                            if let Some(af) = active_form {
                                t.active_form = Some(af);
                            }
                        }
                    }
                }
            }
            RawEvent::UserMessage { text, images, ts_ms } => {
                // Clear previous turn's checklist once a new user prompt starts when all items
                // are already finished, or for Antigravity (`update_steps` is per-request).
                if !tasks.is_empty() {
                    let all_finished = tasks.iter().all(|t| {
                        matches!(t.status, AgentTaskStatus::Done | AgentTaskStatus::Skipped)
                    });
                    if all_finished || agent == AgentKind::Agy {
                        tasks.clear();
                    }
                }
                let idx = drafts.len() + 1;
                drafts.push(DraftTurn {
                    id: format!("turn-{idx}"),
                    user_text: text,
                    user_images: images,
                    started_at_ms: ts_ms,
                    finished_at_ms: ts_ms,
                    items: Vec::new(),
                    tool_index_by_id: HashMap::new(),
                });
            }
            RawEvent::AssistantText { text, ts_ms } => {
                let turn = ensure_draft_turn(&mut drafts, ts_ms);
                update_turn_bounds(turn, ts_ms);
                turn.items.push(DraftItem::Text { text });
            }
            RawEvent::AssistantThinking { text, ts_ms } => {
                let turn = ensure_draft_turn(&mut drafts, ts_ms);
                update_turn_bounds(turn, ts_ms);
                turn.items.push(DraftItem::Thinking { text });
            }
            RawEvent::ToolCall {
                id,
                name,
                category,
                title,
                input_preview,
                diff_preview,
                images,
                ts_ms,
            } => {
                let turn = ensure_draft_turn(&mut drafts, ts_ms);
                update_turn_bounds(turn, ts_ms);
                let item_idx = turn.items.len();
                if !id.is_empty() {
                    turn.tool_index_by_id.insert(id.clone(), item_idx);
                }
                turn.items.push(DraftItem::Tool {
                    call: AgentToolCall {
                        id: if id.is_empty() {
                            format!("tc-{item_idx}")
                        } else {
                            id
                        },
                        name,
                        category,
                        title,
                        input_preview,
                        diff_preview,
                        output_preview: None,
                        is_error: false,
                        duration_secs: None,
                        timestamp_ms: ts_ms,
                    },
                    images,
                    finished_ms: None,
                });
            }
            RawEvent::ToolResult {
                call_id,
                output_preview,
                is_error,
                images,
                ts_ms,
            } => {
                if let Some(turn) = drafts.last_mut() {
                    update_turn_bounds(turn, ts_ms);
                    let target_idx = call_id
                        .as_deref()
                        .and_then(|cid| turn.tool_index_by_id.get(cid).copied())
                        .or_else(|| {
                            // Fallback: attach to the most recent unresolved tool call
                            turn.items.iter().rposition(|it| {
                                matches!(it, DraftItem::Tool { call, .. } if call.output_preview.is_none())
                            })
                        });
                    if let Some(idx) = target_idx {
                        if let Some(DraftItem::Tool {
                            call,
                            images: call_imgs,
                            finished_ms,
                        }) = turn.items.get_mut(idx)
                        {
                            if !output_preview.is_empty() {
                                call.output_preview = Some(output_preview);
                            }
                            call.is_error = is_error;
                            *finished_ms = ts_ms;
                            if let (Some(start), Some(end)) = (call.timestamp_ms, ts_ms) {
                                if end >= start {
                                    call.duration_secs = Some((end - start) / 1000);
                                }
                            }
                            call_imgs.extend(images);
                        }
                    }
                }
            }
        }
    }

    assign_stable_turn_ids(&mut drafts);

    let total_turns = drafts.len();
    let mut total_steps = 0usize;
    let mut turns = Vec::with_capacity(total_turns);

    for (t_idx, draft) in drafts.into_iter().enumerate() {
        let is_last = t_idx + 1 == total_turns;
        let turn = finalize_turn(draft, is_last && is_working);
        if let Some(ref ws) = turn.work_summary {
            total_steps += ws.step_count;
        }
        turns.push(turn);
    }

    let title = explicit_title
        .or_else(|| {
            turns
                .first()
                .map(|t| first_line_truncated(&t.user_text, 48))
                .filter(|s| !s.is_empty())
        })
        .unwrap_or_else(|| {
            if fallback_title.trim().is_empty() {
                agent.display_name().to_string()
            } else {
                fallback_title.trim().to_string()
            }
        });

    if agent == AgentKind::Agy
        && last_orchestrator_turn_idx.is_some_and(|idx| total_turns.saturating_sub(idx) <= 3)
    {
        if usage.thinking_level.is_none() {
            usage.thinking_level = model
                .as_deref()
                .and_then(crate::agent_chat::infer_thinking_level_from_model);
        }
        model = Some(crate::agent_chat::format_orchestrator_model_name(
            model.as_deref(),
        ));
    }

    let usage_opt = crate::agent_chat::merge_usage(
        if usage.is_empty() { None } else { Some(usage) },
        AgentUsageSummary::default(),
        model.as_deref(),
        agent,
    );

    // Drop stale tasks left over from an earlier turn once a newer turn has settled idle.
    if !tasks.is_empty() && !is_working && tasks_turn_idx < turns.len() {
        tasks.clear();
    }

    AgentConversationSnapshot {
        session_id: session_id.to_string(),
        session_path: session_path.to_string(),
        agent,
        driver: AgentChatDriverKind::TranscriptPty,
        title,
        model,
        cwd,
        file_bytes,
        total_steps,
        turns,
        available_sessions: Vec::new(),
        live_tail_lines: Vec::new(),
        tasks,
        usage: usage_opt,
        vt_screen_lines: Vec::new(),
        pending_approval: None,
        has_earlier_history: false,
        earlier_bytes: 0,
    }
}

fn fnv1a64_update(mut h: u64, bytes: &[u8]) -> u64 {
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

/// Assign deterministic, prepend-invariant IDs to turns so loading earlier history at the
/// top of a conversation never mutates the IDs of already-rendered turns below.
fn assign_stable_turn_ids(drafts: &mut [DraftTurn]) {
    let mut seen: HashMap<String, usize> = HashMap::with_capacity(drafts.len());
    for draft in drafts.iter_mut().rev() {
        let mut h: u64 = 0xcbf29ce484222325;
        let user_trimmed = draft.user_text.trim();
        let user_bytes = user_trimmed.as_bytes();
        let user_cap = user_bytes.len().min(512);
        h = fnv1a64_update(h, &user_bytes[..user_cap]);
        h = fnv1a64_update(h, &[0xff]);
        if let Some(ts) = draft.started_at_ms {
            h = fnv1a64_update(h, &ts.to_le_bytes());
        }
        if user_trimmed.is_empty() {
            if let Some(first) = draft.items.first() {
                match first {
                    DraftItem::Text { text } | DraftItem::Thinking { text } => {
                        let b = text.trim().as_bytes();
                        h = fnv1a64_update(h, &b[..b.len().min(128)]);
                    }
                    DraftItem::Tool { call, .. } => {
                        let key = if !call.id.is_empty() {
                            call.id.as_bytes()
                        } else {
                            call.name.as_bytes()
                        };
                        h = fnv1a64_update(h, &key[..key.len().min(128)]);
                    }
                }
            }
        }
        let base = if let Some(ts) = draft.started_at_ms {
            format!("t-{ts}-{:08x}", (h & 0xffff_ffff) as u32)
        } else {
            format!("t-{h:016x}")
        };
        let count = seen.entry(base.clone()).or_insert(0);
        draft.id = if *count == 0 {
            base
        } else {
            format!("{base}-{}", *count)
        };
        *count += 1;
    }
}

fn format_plan_name(raw: &str) -> String {
    let t = raw.trim();
    let mut chars = t.chars();
    match chars.next() {
        Some(c) => format!("{}{}", c.to_ascii_uppercase(), chars.as_str().to_ascii_lowercase()),
        None => String::new(),
    }
}

fn ensure_draft_turn(drafts: &mut Vec<DraftTurn>, ts_ms: Option<u64>) -> &mut DraftTurn {
    if drafts.is_empty() {
        drafts.push(DraftTurn {
            id: "turn-1".to_string(),
            user_text: String::new(),
            user_images: Vec::new(),
            started_at_ms: ts_ms,
            finished_at_ms: ts_ms,
            items: Vec::new(),
            tool_index_by_id: HashMap::new(),
        });
    }
    drafts.last_mut().unwrap()
}

fn update_turn_bounds(turn: &mut DraftTurn, ts_ms: Option<u64>) {
    if let Some(ts) = ts_ms {
        turn.started_at_ms = Some(turn.started_at_ms.map_or(ts, |cur| cur.min(ts)));
        turn.finished_at_ms = Some(turn.finished_at_ms.map_or(ts, |cur| cur.max(ts)));
    }
}

fn is_substantive_assistant_reply(text: &str) -> bool {
    let trimmed = text.trim();
    let chars = trimmed.chars().count();
    if chars >= 400 {
        return true;
    }
    chars >= 200
        && (trimmed.contains("\n##")
            || trimmed.contains("\n- ")
            || trimmed.contains("\n1. ")
            || trimmed.starts_with("### "))
}

fn finalize_turn(draft: DraftTurn, in_progress: bool) -> AgentTurn {
    // Find the last assistant text block that has NO subsequent tool calls:
    // that becomes `final_response`; earlier assistant texts between tool bursts
    // stay inside the collapsible timeline as `AgentNote`s unless they are
    // substantive replies paired with a brief follow-up (e.g. background task notifications).
    let last_tool_idx = draft
        .items
        .iter()
        .rposition(|it| matches!(it, DraftItem::Tool { .. }));
    let final_text_idx = draft.items.iter().enumerate().rev().find_map(|(i, it)| {
        if matches!(it, DraftItem::Text { .. }) && last_tool_idx.is_none_or(|lt| i > lt) {
            Some(i)
        } else {
            None
        }
    });
    let final_text_chars: usize = final_text_idx
        .and_then(|i| match &draft.items[i] {
            DraftItem::Text { text } => Some(text.trim().chars().count()),
            _ => None,
        })
        .unwrap_or(0);

    let mut final_response_parts: Vec<String> = Vec::new();
    let mut timeline: Vec<TimelineBlock> = Vec::new();

    // Pending tool burst accumulator
    let mut pending_tools: Vec<AgentToolCall> = Vec::new();
    let mut pending_images: Vec<AgentImageRef> = Vec::new();
    let mut group_start_ms: Option<u64> = None;
    let mut group_end_ms: Option<u64> = None;

    // Roll-up metrics for the whole turn
    let mut total_tool_steps = 0usize;
    let mut touched_files: HashSet<String> = HashSet::new();
    let mut all_images: HashSet<String> = HashSet::new();
    let mut total_commands = 0usize;

    let flush_group = |pending_tools: &mut Vec<AgentToolCall>,
                       pending_images: &mut Vec<AgentImageRef>,
                       group_start_ms: &mut Option<u64>,
                       group_end_ms: &mut Option<u64>,
                       timeline: &mut Vec<TimelineBlock>,
                       turn_id: &str| {
        if pending_tools.is_empty() {
            return;
        }
        let tools = std::mem::take(pending_tools);
        let imgs = dedup_images(std::mem::take(pending_images));
        let (summary, icon_kind) = summarize_tool_group(&tools, imgs.len());
        let duration_secs = match (*group_start_ms, *group_end_ms) {
            (Some(s), Some(e)) if e > s => Some((e - s) / 1000),
            _ => {
                let sum: u64 = tools.iter().filter_map(|t| t.duration_secs).sum();
                (sum > 0).then_some(sum)
            }
        };
        *group_start_ms = None;
        *group_end_ms = None;
        let gid = format!("{turn_id}-grp-{}", timeline.len());
        timeline.push(TimelineBlock::StepGroup {
            id: gid,
            summary,
            icon_kind,
            duration_secs,
            tool_calls: tools,
            images: imgs,
        });
    };

    for (idx, item) in draft.items.into_iter().enumerate() {
        if let Some(ft_idx) = final_text_idx {
            if let DraftItem::Text { ref text } = item {
                let is_post_tool = last_tool_idx.is_none_or(|lt| idx > lt);
                let chars = text.trim().chars().count();
                let keep_in_final = idx >= ft_idx
                    || (is_post_tool
                        && (is_substantive_assistant_reply(text)
                            || (chars >= 100
                                && final_text_chars < 100
                                && chars >= final_text_chars * 2)));
                if keep_in_final {
                    if final_response_parts.last().map(|s| s.as_str()) != Some(text.as_str()) {
                        final_response_parts.push(text.clone());
                    }
                    continue;
                }
            }
        }

        match item {
            DraftItem::Tool {
                call,
                images,
                finished_ms,
            } => {
                total_tool_steps += 1;
                match call.category {
                    ToolCategory::Command => total_commands += 1,
                    ToolCategory::ReadFile | ToolCategory::WriteFile => {
                        if !call.input_preview.is_empty() {
                            touched_files.insert(call.input_preview.clone());
                        }
                    }
                    ToolCategory::ReadImage => {
                        if !call.input_preview.is_empty() {
                            all_images.insert(call.input_preview.clone());
                        }
                    }
                    _ => {}
                }
                for img in &images {
                    all_images.insert(img.path.clone());
                }
                if let Some(ts) = call.timestamp_ms {
                    group_start_ms = Some(group_start_ms.map_or(ts, |cur| cur.min(ts)));
                    group_end_ms = Some(group_end_ms.map_or(ts, |cur| cur.max(ts)));
                }
                if let Some(end_ts) = finished_ms {
                    group_end_ms = Some(group_end_ms.map_or(end_ts, |cur| cur.max(end_ts)));
                }
                pending_tools.push(call);
                pending_images.extend(images);
            }
            DraftItem::Text { text, .. } => {
                flush_group(
                    &mut pending_tools,
                    &mut pending_images,
                    &mut group_start_ms,
                    &mut group_end_ms,
                    &mut timeline,
                    &draft.id,
                );
                let nid = format!("{}-note-{}", draft.id, timeline.len());
                timeline.push(TimelineBlock::AgentNote {
                    id: nid,
                    text,
                    is_thinking: false,
                });
            }
            DraftItem::Thinking { text, .. } => {
                // Keep concise thinking summaries if there are tool calls in this turn;
                // flush preceding tool burst first only if it's a substantial reasoning note.
                let compact = first_paragraph_compact(&text, 280);
                if !compact.is_empty() && last_tool_idx.is_some() {
                    // Only split groups for thinking if we don't already have an adjacent note
                    let prev_is_note = matches!(timeline.last(), Some(TimelineBlock::AgentNote { .. }));
                    if !prev_is_note && pending_tools.is_empty() {
                        let nid = format!("{}-think-{}", draft.id, timeline.len());
                        timeline.push(TimelineBlock::AgentNote {
                            id: nid,
                            text: compact,
                            is_thinking: true,
                        });
                    }
                }
            }
        }
    }

    flush_group(
        &mut pending_tools,
        &mut pending_images,
        &mut group_start_ms,
        &mut group_end_ms,
        &mut timeline,
        &draft.id,
    );

    if !in_progress {
        let after_chars: usize = final_response_parts.iter().map(|s| s.chars().count()).sum();
        if let Some(note_pos) = timeline.iter().rposition(|b| {
            matches!(
                b,
                TimelineBlock::AgentNote {
                    is_thinking: false,
                    text,
                    ..
                } if is_substantive_assistant_reply(text)
            )
        }) {
            let note_chars = match &timeline[note_pos] {
                TimelineBlock::AgentNote { text, .. } => text.chars().count(),
                _ => 0,
            };
            let should_promote =
                after_chars == 0 || (after_chars < 350 && note_chars >= after_chars * 2);
            if should_promote {
                if let TimelineBlock::AgentNote { text, .. } = timeline.remove(note_pos) {
                    if final_response_parts.first().map(|s| s.as_str()) != Some(text.as_str()) {
                        final_response_parts.insert(0, text);
                    }
                }
            }
        }
    }

    let duration_secs = match (draft.started_at_ms, draft.finished_at_ms) {
        (Some(s), Some(e)) if e >= s => Some((e - s) / 1000),
        _ => None,
    };

    let work_summary = if total_tool_steps > 0 || !timeline.is_empty() {
        let dur = duration_secs.unwrap_or(0);
        let headline = format_work_headline(
            dur,
            total_tool_steps,
            touched_files.len(),
            all_images.len(),
        );
        Some(TurnWorkSummary {
            duration_secs: dur,
            step_count: total_tool_steps,
            files_touched: touched_files.len(),
            images_count: all_images.len(),
            commands_count: total_commands,
            headline,
        })
    } else {
        None
    };

    let final_response = if final_response_parts.is_empty() {
        None
    } else {
        Some(final_response_parts.join("\n\n"))
    };

    AgentTurn {
        id: draft.id,
        user_text: draft.user_text,
        user_images: draft.user_images,
        started_at_ms: draft.started_at_ms,
        finished_at_ms: draft.finished_at_ms,
        duration_secs,
        work_summary,
        timeline,
        final_response,
        in_progress,
    }
}

fn summarize_tool_group(tools: &[AgentToolCall], img_count: usize) -> (String, String) {
    let mut imgs = 0usize;
    let mut reads = 0usize;
    let mut writes = 0usize;
    let mut cmds = 0usize;
    let mut searches = 0usize;
    let mut others = 0usize;

    for tc in tools {
        match tc.category {
            ToolCategory::ReadImage => imgs += 1,
            ToolCategory::ReadFile => reads += 1,
            ToolCategory::WriteFile => writes += 1,
            ToolCategory::Command => cmds += 1,
            ToolCategory::Search | ToolCategory::Web => searches += 1,
            ToolCategory::Subagent | ToolCategory::Other => others += 1,
        }
    }
    let effective_imgs = imgs.max(img_count);

    let mut parts: Vec<String> = Vec::new();
    if effective_imgs > 0 {
        parts.push(plural(effective_imgs, "read 1 image", "read {} images"));
    }
    if reads > 0 {
        parts.push(plural(reads, "read 1 file", "read {} files"));
    }
    if writes > 0 {
        parts.push(plural(writes, "wrote 1 file", "wrote {} files"));
    }
    if cmds > 0 {
        parts.push(plural(cmds, "ran 1 command", "ran {} commands"));
    }
    if searches > 0 {
        parts.push(plural(searches, "searched once", "searched {} times"));
    }
    if others > 0 {
        parts.push(plural(others, "used 1 tool", "used {} tools"));
    }

    let summary = if parts.is_empty() {
        format!("Used {} tools", tools.len())
    } else {
        let mut s = parts.join(", ");
        // Capitalize first letter
        if let Some(first) = s.get_mut(0..1) {
            first.make_ascii_uppercase();
        }
        s
    };

    let icon_kind = if effective_imgs > 0 {
        "image"
    } else if writes > 0 || reads > 0 {
        "file"
    } else if cmds > 0 {
        "command"
    } else if searches > 0 {
        "search"
    } else {
        "tool"
    };

    (summary, icon_kind.to_string())
}

fn format_work_headline(
    duration_secs: u64,
    steps: usize,
    files: usize,
    images: usize,
) -> String {
    let mut parts = Vec::new();
    if duration_secs > 0 {
        parts.push(format!("Worked {}", format_duration(duration_secs)));
    } else {
        parts.push("Worked".to_string());
    }
    if steps > 0 {
        parts.push(if steps == 1 {
            "1 step".to_string()
        } else {
            format!("{steps} steps")
        });
    }
    if files > 0 {
        parts.push(if files == 1 {
            "1 file".to_string()
        } else {
            format!("{files} files")
        });
    }
    if images > 0 {
        parts.push(if images == 1 {
            "1 picture".to_string()
        } else {
            format!("{images} pictures")
        });
    }
    parts.join(" · ")
}

pub fn format_duration(secs: u64) -> String {
    if secs < 60 {
        format!("{secs}s")
    } else if secs < 3600 {
        let m = secs / 60;
        let s = secs % 60;
        if s == 0 {
            format!("{m}m")
        } else {
            format!("{m}m {s}s")
        }
    } else {
        let h = secs / 3600;
        let m = (secs % 3600) / 60;
        if m == 0 {
            format!("{h}h")
        } else {
            format!("{h}h {m}m")
        }
    }
}

fn plural(n: usize, singular: &str, plural_tmpl: &str) -> String {
    if n == 1 {
        singular.to_string()
    } else {
        plural_tmpl.replace("{}", &n.to_string())
    }
}

fn short_filename(path: &str) -> String {
    path.rsplit(['/', '\\'])
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or(path)
        .to_string()
}

fn first_line_truncated(s: &str, max_chars: usize) -> String {
    let line = s.lines().find(|l| !l.trim().is_empty()).unwrap_or("").trim();
    if line.char_indices().nth(max_chars).is_none() {
        line.to_string()
    } else {
        let keep = max_chars.saturating_sub(1);
        let byte_idx = line
            .char_indices()
            .nth(keep)
            .map(|(i, _)| i)
            .unwrap_or(line.len());
        let mut out = String::with_capacity(byte_idx + 3);
        out.push_str(&line[..byte_idx]);
        out.push('…');
        out
    }
}

fn first_paragraph_compact(s: &str, max_chars: usize) -> String {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let para = trimmed.split("\n\n").next().unwrap_or(trimmed).trim();
    if para.char_indices().nth(max_chars).is_none() {
        para.to_string()
    } else {
        let keep = max_chars.saturating_sub(1);
        let byte_idx = para
            .char_indices()
            .nth(keep)
            .map(|(i, _)| i)
            .unwrap_or(para.len());
        let mut out = String::with_capacity(byte_idx + 3);
        out.push_str(&para[..byte_idx]);
        out.push('…');
        out
    }
}

fn truncate_preview(s: &str, max_chars: usize) -> String {
    let trimmed = s.trim();
    match trimmed.char_indices().nth(max_chars) {
        None => trimmed.to_string(),
        Some((byte_idx, _)) => {
            let mut out = String::with_capacity(byte_idx + 3);
            out.push_str(&trimmed[..byte_idx]);
            out.push('…');
            out
        }
    }
}

/// Minimal RFC-3339 / ISO-8601 UTC timestamp parser (`YYYY-MM-DDTHH:MM:SS(.fff)Z`) -> epoch ms.
pub fn parse_iso_ms(s: &str) -> Option<u64> {
    let b = s.as_bytes();
    if b.len() < 19 {
        return None;
    }
    let y: i64 = s.get(0..4)?.parse().ok()?;
    let m: i64 = s.get(5..7)?.parse().ok()?;
    let d: i64 = s.get(8..10)?.parse().ok()?;
    let hh: i64 = s.get(11..13)?.parse().ok()?;
    let mm: i64 = s.get(14..16)?.parse().ok()?;
    let ss: i64 = s.get(17..19)?.parse().ok()?;
    let days = days_from_civil(y, m, d);
    let secs = days * 86400 + hh * 3600 + mm * 60 + ss;
    if secs < 0 {
        return None;
    }
    // Optional fractional seconds
    let mut ms: u64 = 0;
    if b.get(19) == Some(&b'.') {
        let frac: String = s[20..].chars().take_while(|c| c.is_ascii_digit()).collect();
        if !frac.is_empty() {
            let mut padded = frac;
            while padded.len() < 3 {
                padded.push('0');
            }
            ms = padded[..3].parse().unwrap_or(0);
        }
    }
    Some((secs as u64) * 1000 + ms)
}

/// Howard Hinnant's civil-from-days inverse (UTC days since 1970-01-01).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_claude_code_transcript_into_grouped_timeline_and_final_reply() {
        let jsonl = r#"
{"type":"ai-title","aiTitle":"Fix mobile layout","sessionId":"s1"}
{"type":"user","isSidechain":false,"timestamp":"2026-12-18T10:00:00.000Z","message":{"role":"user","content":"Check the screenshot and run tests"}}
{"type":"assistant","isSidechain":false,"timestamp":"2026-12-18T10:00:05.000Z","message":{"id":"m1","model":"claude-sonnet-4-6","content":[{"type":"tool_use","id":"t1","name":"Read","input":{"file_path":"/tmp/screen.png"}},{"type":"tool_use","id":"t2","name":"Bash","input":{"command":"cargo test","description":"Run cargo test"}}]}}
{"type":"user","isSidechain":false,"timestamp":"2026-12-18T10:00:25.000Z","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":"image ok"},{"type":"tool_result","tool_use_id":"t2","content":"all passed"}]}}
{"type":"assistant","isSidechain":false,"timestamp":"2026-12-18T10:00:30.000Z","message":{"id":"m2","model":"claude-sonnet-4-6","content":[{"type":"text","text":"Tests passed, now checking Swift view."}]}}
{"type":"assistant","isSidechain":false,"timestamp":"2026-12-18T10:00:32.000Z","message":{"id":"m3","model":"claude-sonnet-4-6","content":[{"type":"tool_use","id":"t3","name":"Edit","input":{"file_path":"/repo/App.swift"}}]}}
{"type":"user","isSidechain":false,"timestamp":"2026-12-18T10:00:40.000Z","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t3","content":"updated"}]}}
{"type":"assistant","isSidechain":false,"timestamp":"2026-12-18T10:00:50.000Z","message":{"id":"m4","model":"claude-sonnet-4-6","content":[{"type":"text","text":"All fixed! Here is the summary."}]}}
"#;

        let snap = parse_transcript(
            AgentKind::Claude,
            "s1",
            "/Users/me/.claude/projects/repo/s1.jsonl",
            "fallback",
            jsonl,
            1024,
            false,
        );
        assert_eq!(snap.title, "Fix mobile layout");
        assert_eq!(snap.model.as_deref(), Some("claude-sonnet-4-6"));
        assert_eq!(snap.turns.len(), 1);
        let turn = &snap.turns[0];
        assert_eq!(turn.user_text, "Check the screenshot and run tests");
        assert_eq!(turn.final_response.as_deref(), Some("All fixed! Here is the summary."));
        assert_eq!(turn.timeline.len(), 3); // StepGroup -> AgentNote -> StepGroup
        let ws = turn.work_summary.as_ref().unwrap();
        assert_eq!(ws.step_count, 3);
        assert_eq!(ws.images_count, 1);
        assert_eq!(ws.files_touched, 1);
        assert_eq!(ws.commands_count, 1);
        assert_eq!(ws.duration_secs, 50);
        if let TimelineBlock::StepGroup { summary, images, .. } = &turn.timeline[0] {
            assert!(summary.contains("Read 1 image"));
            assert!(summary.contains("ran 1 command"));
            assert_eq!(images.len(), 1);
            assert_eq!(images[0].filename, "screen.png");
        } else {
            panic!("expected first block to be StepGroup");
        }
    }

    #[test]
    fn parses_codex_modern_and_legacy_records() {
        let jsonl = r#"
{"type":"session_meta","timestamp":"2026-12-18T12:00:00.000Z","payload":{"cwd":"/repo/app","id":"c1"}}
{"type":"event_msg","timestamp":"2026-12-18T12:00:01.000Z","payload":{"type":"thread_settings_applied","thread_settings":{"model":"gpt-5-codex"}}}
{"type":"event_msg","timestamp":"2026-12-18T12:00:02.000Z","payload":{"type":"user_message","message":"Fix the build"}}
{"type":"response_item","timestamp":"2026-12-18T12:00:04.000Z","payload":{"type":"function_call","call_id":"call_1","name":"shell_command","arguments":"{\"command\":\"cargo check\"}"}}
{"type":"response_item","timestamp":"2026-12-18T12:00:10.000Z","payload":{"type":"function_call_output","call_id":"call_1","output":"Exit code: 0\nFinished"}}
{"type":"event_msg","timestamp":"2026-12-18T12:00:12.000Z","payload":{"type":"agent_message","message":"Build is green!"}}
"#;

        let snap = parse_transcript(AgentKind::Codex, "c1", "/tmp/rollout.jsonl", "Codex", jsonl, 512, false);
        assert_eq!(snap.cwd.as_deref(), Some("/repo/app"));
        assert_eq!(snap.model.as_deref(), Some("gpt-5-codex"));
        assert_eq!(snap.turns.len(), 1);
        assert_eq!(snap.turns[0].user_text, "Fix the build");
        assert_eq!(snap.turns[0].final_response.as_deref(), Some("Build is green!"));
        assert_eq!(snap.turns[0].work_summary.as_ref().unwrap().commands_count, 1);
    }

    #[test]
    fn parses_agy_transcript_with_user_media_and_tool_calls() {
        let jsonl = r#"
{"step_index":0,"type":"USER_INPUT","created_at":"2026-12-18T09:20:32Z","content":"<USER_REQUEST>\nevaluate chat ui\n</USER_REQUEST>\n<ADDITIONAL_METADATA>time</ADDITIONAL_METADATA>","media":[{"mime_type":"image/jpeg","uri":"file:///tmp/shot.jpg"}]}
{"step_index":1,"type":"PLANNER_RESPONSE","created_at":"2026-12-18T09:20:40Z","model":"gemini-4","thinking":"Inspecting files","tool_calls":[{"name":"run_command","args":{"CommandLine":"ls -la","toolSummary":"List repo"}}]}
{"step_index":2,"type":"GENERIC","created_at":"2026-12-18T09:20:42Z","status":"DONE","exit_code":0,"content":"Cargo.toml"}
{"step_index":3,"type":"PLANNER_RESPONSE","created_at":"2026-12-18T09:20:50Z","model":"gemini-4","content":"Here is the evaluation."}
"#;

        let snap = parse_transcript(AgentKind::Agy, "a1", "/tmp/transcript.jsonl", "Agy", jsonl, 400, false);
        assert_eq!(snap.turns.len(), 1);
        assert_eq!(snap.turns[0].user_text, "evaluate chat ui");
        assert_eq!(snap.turns[0].user_images.len(), 1);
        assert_eq!(snap.turns[0].user_images[0].path, "/tmp/shot.jpg");
        assert_eq!(snap.turns[0].final_response.as_deref(), Some("Here is the evaluation."));
        assert_eq!(snap.turns[0].work_summary.as_ref().unwrap().step_count, 1);
    }

    #[test]
    fn extracts_tasks_across_agy_codex_and_claude() {
        // 1. agy update_steps (JSON-encoded string inside args.steps)
        let agy_jsonl = r#"
{"step_index":0,"type":"USER_INPUT","content":"<USER_REQUEST>ship it</USER_REQUEST>"}
{"step_index":1,"type":"PLANNER_RESPONSE","tool_calls":[{"name":"update_steps","args":{"steps":"[{\"title\":\"Build core\",\"status\":\"done\"},{\"title\":\"Wire UI\",\"status\":\"in_progress\"}]"}}]}
{"step_index":2,"type":"GENERIC","status":"DONE","content":"OK"}
"#;
        let agy_snap = parse_transcript(AgentKind::Agy, "a1", "/tmp/t.jsonl", "Agy", agy_jsonl, 200, true);
        assert_eq!(agy_snap.tasks.len(), 2);
        assert_eq!(agy_snap.tasks[0].title, "Build core");
        assert_eq!(agy_snap.tasks[0].status, AgentTaskStatus::Done);
        assert_eq!(agy_snap.tasks[1].status, AgentTaskStatus::InProgress);

        // 2. Codex update_plan
        let codex_jsonl = r#"
{"type":"function_call","name":"update_plan","arguments":"{\"plan\":[{\"step\":\"Cache sizes\",\"status\":\"completed\"},{\"step\":\"Run tests\",\"status\":\"pending\"}]}"}
"#;
        let codex_snap = parse_transcript(AgentKind::Codex, "c1", "/tmp/c.jsonl", "Codex", codex_jsonl, 200, false);
        assert_eq!(codex_snap.tasks.len(), 2);
        assert_eq!(codex_snap.tasks[0].status, AgentTaskStatus::Done);
        assert_eq!(codex_snap.tasks[1].status, AgentTaskStatus::Pending);

        // 3. Claude TaskCreate + TaskUpdate
        let claude_jsonl = r#"
{"type":"assistant","message":{"id":"m1","content":[{"type":"tool_use","id":"t1","name":"TaskCreate","input":{"subject":"Implement parser","activeForm":"Implementing parser"}},{"type":"tool_use","id":"t2","name":"TaskCreate","input":{"subject":"Add tests"}}]}}
{"type":"assistant","message":{"id":"m2","content":[{"type":"tool_use","id":"t3","name":"TaskUpdate","input":{"taskId":"1","status":"in_progress"}},{"type":"tool_use","id":"t4","name":"TaskUpdate","input":{"taskId":"2","status":"deleted"}}]}}
"#;
        let claude_snap = parse_transcript(AgentKind::Claude, "cl1", "/tmp/cl.jsonl", "Claude", claude_jsonl, 200, true);
        assert_eq!(claude_snap.tasks.len(), 1);
        assert_eq!(claude_snap.tasks[0].title, "Implement parser");
        assert_eq!(claude_snap.tasks[0].active_form.as_deref(), Some("Implementing parser"));
        assert_eq!(claude_snap.tasks[0].status, AgentTaskStatus::InProgress);

        // 4. Stale completed tasks from an earlier turn clear when a new user turn starts
        let agy_followup = r#"
{"step_index":0,"type":"USER_INPUT","content":"<USER_REQUEST>ship it</USER_REQUEST>"}
{"step_index":1,"type":"PLANNER_RESPONSE","tool_calls":[{"name":"update_steps","args":{"steps":"[{\"title\":\"Build core\",\"status\":\"done\"}]"}}]}
{"step_index":2,"type":"PLANNER_RESPONSE","content":"All done."}
{"step_index":3,"type":"USER_INPUT","content":"<USER_REQUEST>quick follow-up question</USER_REQUEST>"}
{"step_index":4,"type":"PLANNER_RESPONSE","content":"Here is the answer."}
"#;
        let agy_followup_snap =
            parse_transcript(AgentKind::Agy, "a2", "/tmp/t2.jsonl", "Agy", agy_followup, 200, false);
        assert!(agy_followup_snap.tasks.is_empty());
    }

    #[test]
    fn parses_omp_and_pi_tree_transcripts_ignoring_abandoned_branches() {
        let jsonl = r#"
{"type":"title","v":1,"title":"Explain registration flow","source":"auto"}
{"type":"session","version":3,"id":"s-omp","timestamp":"2026-12-08T07:04:41.100Z","cwd":"/Users/me/proj/app"}
{"type":"model_change","id":"n1","parentId":null,"timestamp":"2026-12-08T07:04:41.191Z","runtime":{"version":"19.4.7"},"model":"claude-sonnet-4-6"}
{"type":"message","id":"n2","parentId":"n1","timestamp":"2026-12-08T07:05:00.000Z","runtime":{"version":"19.4.7"},"message":{"role":"user","content":[{"type":"text","text":"Check the auth handler"}],"timestamp":1796713500000}}
{"type":"message","id":"n_abandoned","parentId":"n2","timestamp":"2026-12-08T07:05:05.000Z","runtime":{"version":"19.4.7"},"message":{"role":"assistant","content":[{"type":"text","text":"Abandoned wrong branch reply"}],"timestamp":1796713505000}}
{"type":"message","id":"n3","parentId":"n2","timestamp":"2026-12-08T07:05:10.000Z","runtime":{"version":"19.4.7"},"message":{"role":"assistant","model":"claude-sonnet-4-6","content":[{"type":"thinking","thinking":"Reading auth.rs"},{"type":"toolCall","id":"call_1","name":"read","arguments":{"i":"Read auth handler","path":"/Users/me/proj/app/src/auth.rs"},"intent":"Read auth handler"},{"type":"toolCall","id":"call_2","name":"edit","arguments":{"path":"/Users/me/proj/app/src/auth.rs","oldText":"let ok = false;","newText":"let ok = true;"}}],"usage":{"input":12000,"output":250,"cacheRead":2000,"cacheWrite":0},"contextSnapshot":{"promptTokens":14000},"timestamp":1796713510000}}
{"type":"model_usage","id":"n_pred","parentId":"n3","timestamp":"2026-12-08T07:05:11.000Z","runtime":{"version":"19.4.7"},"purpose":"composer-prediction","usage":{"input":0,"output":0}}
{"type":"message","id":"n4","parentId":"n3","timestamp":"2026-12-08T07:05:12.000Z","runtime":{"version":"19.4.7"},"message":{"role":"toolResult","toolCallId":"call_1","toolName":"read","content":[{"type":"text","text":"fn auth() {}"}],"isError":false,"timestamp":1796713512000}}
{"type":"message","id":"n5","parentId":"n4","timestamp":"2026-12-08T07:05:14.000Z","runtime":{"version":"19.4.7"},"message":{"role":"toolResult","toolCallId":"call_2","toolName":"edit","content":[{"type":"text","text":"Updated"}],"isError":false,"timestamp":1796713514000}}
{"type":"message","id":"n6","parentId":"n5","timestamp":"2026-12-08T07:05:20.000Z","runtime":{"version":"19.4.7"},"message":{"role":"assistant","model":"claude-sonnet-4-6","content":[{"type":"text","text":"Fixed `auth.rs`!"}],"usage":{"input":15000,"output":80,"cacheRead":0,"cacheWrite":0},"timestamp":1796713520000}}
"#;

        assert_eq!(detect_agent_from_jsonl(jsonl), AgentKind::Omp);
        let snap = parse_transcript(
            AgentKind::Omp,
            "s-omp",
            "/Users/me/.omp/agent/sessions/-proj-app/s-omp.jsonl",
            "OMP",
            jsonl,
            2048,
            false,
        );
        assert_eq!(snap.title, "Explain registration flow");
        assert_eq!(snap.cwd.as_deref(), Some("/Users/me/proj/app"));
        assert_eq!(snap.model.as_deref(), Some("claude-sonnet-4-6"));
        assert_eq!(snap.turns.len(), 1);
        let turn = &snap.turns[0];
        assert_eq!(turn.user_text, "Check the auth handler");
        assert_eq!(turn.final_response.as_deref(), Some("Fixed `auth.rs`!"));
        assert!(!format!("{:?}", turn).contains("Abandoned wrong branch reply"));
        let ws = turn.work_summary.as_ref().unwrap();
        assert_eq!(ws.step_count, 2);
        assert_eq!(ws.files_touched, 1);
        let usage = snap.usage.as_ref().unwrap();
        assert_eq!(usage.context_tokens, 15_000);

        // Plain `pi` transcript without `runtime` auto-detects as AgentKind::Pi
        let pi_jsonl = r#"
{"type":"session","version":3,"id":"s-pi","timestamp":"2026-12-08T08:00:00.000Z","cwd":"/repo/pi"}
{"type":"session_info","name":"Pi refactor"}
{"type":"message","id":"p1","parentId":null,"timestamp":"2026-12-08T08:00:01.000Z","message":{"role":"user","content":"Hello pi"}}
{"type":"message","id":"p2","parentId":"p1","timestamp":"2026-12-08T08:00:03.000Z","message":{"role":"assistant","model":"gpt-5.2","content":[{"type":"text","text":"Hi there!"}]}}
"#;
        assert_eq!(detect_agent_from_jsonl(pi_jsonl), AgentKind::Pi);
        let pi_snap = parse_transcript(AgentKind::Unknown, "s-pi", "/tmp/pi.jsonl", "Pi", pi_jsonl, 512, false);
        assert_eq!(pi_snap.title, "Pi refactor");
        assert_eq!(pi_snap.turns.len(), 1);
        assert_eq!(pi_snap.turns[0].final_response.as_deref(), Some("Hi there!"));
    }

    #[test]
    fn parses_opencode_v2_synthetic_jsonl_with_tools_diffs_usage_and_variant() {
        let jsonl = r#"
{"type":"opencode_session","id":"ses_abc","title":"SSH support for rex","directory":"/repo/chompy","agent":"build","model":{"id":"gemini-4-neon","providerID":"google-ai-plan","variant":"high"},"cost":0.42,"todos":[{"content":"Add SSH parser","status":"completed"},{"content":"Run APK build","status":"in_progress"}]}
{"type":"opencode_message","id":"m1","role":"user","time_created":1797259217629,"data":{"text":"Add stacked program icons","files":[]},"parts":[]}
{"type":"opencode_message","id":"m2","role":"assistant","time_created":1797259423699,"data":{"agent":"build","model":{"id":"gemini-4-neon","providerID":"google-ai-plan","variant":"high"},"tokens":{"input":2310,"output":487,"reasoning":56,"cache":{"read":200000,"write":0}}},"parts":[{"type":"reasoning","text":"Checking Present.kt"},{"type":"tool","id":"call_1","name":"edit","state":{"status":"completed","input":{"path":"app/Present.kt","oldString":"val a = 1","newString":"val a = 2"},"content":[{"type":"text","text":"Edited Present.kt"}]}},{"type":"tool","id":"call_2","name":"shell","state":{"status":"completed","input":{"command":"./gradlew assembleDebug"},"content":[{"type":"text","text":"BUILD SUCCESSFUL"}]}}]}
{"type":"opencode_message","id":"m3","role":"assistant","time_created":1797259433872,"data":{"agent":"build","model":{"id":"gemini-4-neon","providerID":"google-ai-plan","variant":"high"},"tokens":{"input":2500,"output":220,"cache":{"read":210000,"write":0}}},"parts":[{"type":"text","text":"Implemented stacked icons and verified the APK build."}]}
"#;

        assert_eq!(detect_agent_from_jsonl(jsonl), AgentKind::OpenCode);
        let snap = parse_transcript(
            AgentKind::OpenCode,
            "ses_abc",
            "opencode:///Users/me/.local/share/opencode/opencode.db#ses_abc",
            "OpenCode",
            jsonl,
            1024,
            true,
        );
        assert_eq!(snap.title, "SSH support for rex");
        assert_eq!(snap.cwd.as_deref(), Some("/repo/chompy"));
        assert_eq!(snap.model.as_deref(), Some("gemini-4-neon"));
        assert_eq!(snap.tasks.len(), 2);
        assert_eq!(snap.tasks[0].status, AgentTaskStatus::Done);
        assert_eq!(snap.tasks[1].status, AgentTaskStatus::InProgress);
        assert_eq!(snap.turns.len(), 1);
        let turn = &snap.turns[0];
        assert_eq!(turn.user_text, "Add stacked program icons");
        assert_eq!(
            turn.final_response.as_deref(),
            Some("Implemented stacked icons and verified the APK build.")
        );
        let ws = turn.work_summary.as_ref().unwrap();
        assert_eq!(ws.step_count, 2);
        assert_eq!(ws.files_touched, 1);
        assert_eq!(ws.commands_count, 1);
        let usage = snap.usage.as_ref().unwrap();
        assert_eq!(usage.thinking_level.as_deref(), Some("High"));
        assert_eq!(usage.mode_label.as_deref(), Some("Build"));
        assert_eq!(usage.cost_label.as_deref(), Some("$0.42"));
        assert_eq!(usage.context_tokens, 212_500);
    }

    #[test]
    fn parses_hermes_synthetic_jsonl_with_tools_diffs_todos_and_reasoning() {
        let jsonl = r#"
{"type":"hermes_session","id":"20261213_170856_a779c8","title":"Fix Sunshine probe","cwd":"/Users/zfu/proj/retty","model":"magpie-route/codex/gpt-6.2-sol","model_config":"{\"reasoning_config\":{\"enabled\":true,\"effort\":\"high\"}}","input_tokens":12000,"output_tokens":3400,"cache_read_tokens":40000,"cache_write_tokens":0,"actual_cost_usd":0.18}
{"type":"hermes_message","id":1,"role":"user","content":"Check why sunshine crashes and patch the script","timestamp":1797177800.0}
{"type":"hermes_message","id":2,"role":"assistant","content":"","reasoning":"Let me inspect the script and update todos.","tool_calls":"[{\"id\":\"call_1\",\"type\":\"function\",\"function\":{\"name\":\"terminal\",\"arguments\":\"{\\\"command\\\":\\\"ls -la\\\"}\"}},{\"id\":\"call_2\",\"type\":\"function\",\"function\":{\"name\":\"patch\",\"arguments\":\"{\\\"path\\\":\\\"/tmp/probe.js\\\",\\\"mode\\\":\\\"replace\\\"}\"}},{\"id\":\"call_3\",\"type\":\"function\",\"function\":{\"name\":\"todo\",\"arguments\":\"{\\\"merge\\\":false,\\\"todos\\\":[{\\\"id\\\":\\\"t1\\\",\\\"content\\\":\\\"Patch probe.js\\\",\\\"status\\\":\\\"in_progress\\\"}]}\"}}]","timestamp":1797177805.0}
{"type":"hermes_message","id":3,"role":"tool","tool_call_id":"call_1","tool_name":"terminal","content":"{\"output\":\"total 8\\nprobe.js\",\"exit_code\":0}","timestamp":1797177806.0}
{"type":"hermes_message","id":4,"role":"tool","tool_call_id":"call_2","tool_name":"patch","content":"{\"success\":true,\"diff\":\"--- a/probe.js\\n+++ b/probe.js\\n@@ -1 +1 @@\\n-old\\n+new\"}","timestamp":1797177807.0}
{"type":"hermes_message","id":5,"role":"tool","tool_call_id":"call_3","tool_name":"todo","content":"{\"todos\":[{\"id\":\"t1\",\"content\":\"Patch probe.js\",\"status\":\"completed\"}]}","timestamp":1797177808.0}
{"type":"hermes_message","id":6,"role":"assistant","content":"Patched `probe.js` and verified the fix.","timestamp":1797177812.0}
"#;

        assert_eq!(detect_agent_from_jsonl(jsonl), AgentKind::Hermes);
        let snap = parse_transcript(
            AgentKind::Hermes,
            "20261213_170856_a779c8",
            "hermes:///Users/zfu/.hermes/state.db#20261213_170856_a779c8",
            "Hermes",
            jsonl,
            1024,
            false,
        );
        assert_eq!(snap.title, "Fix Sunshine probe");
        assert_eq!(snap.cwd.as_deref(), Some("/Users/zfu/proj/retty"));
        assert_eq!(snap.model.as_deref(), Some("magpie-route/codex/gpt-6.2-sol"));
        assert_eq!(snap.tasks.len(), 1);
        assert_eq!(snap.tasks[0].title, "Patch probe.js");
        assert_eq!(snap.tasks[0].status, AgentTaskStatus::Done);
        assert_eq!(snap.turns.len(), 1);
        let turn = &snap.turns[0];
        assert_eq!(turn.user_text, "Check why sunshine crashes and patch the script");
        assert_eq!(
            turn.final_response.as_deref(),
            Some("Patched `probe.js` and verified the fix.")
        );
        let ws = turn.work_summary.as_ref().unwrap();
        assert_eq!(ws.step_count, 3);
        assert_eq!(ws.commands_count, 1);
        assert_eq!(ws.files_touched, 1);
        // Verify patch diff was attached to the patch tool call
        let patch_call = turn
            .timeline
            .iter()
            .filter_map(|b| match b {
                TimelineBlock::StepGroup { tool_calls, .. } => Some(tool_calls.as_slice()),
                _ => None,
            })
            .flatten()
            .find(|tc| tc.name == "patch")
            .expect("patch tool call present");
        assert!(patch_call
            .diff_preview
            .as_deref()
            .unwrap_or("")
            .contains("+new"));
        let usage = snap.usage.as_ref().unwrap();
        assert_eq!(usage.thinking_level.as_deref(), Some("High"));
        assert_eq!(usage.cost_label.as_deref(), Some("$0.18"));
    }

    #[test]
    fn incremental_parser_matches_full_parse_for_agy_claude_and_codex() {
        // 1. Antigravity (agy) split across tool call -> tool result -> second turn
        let agy_c1 = concat!(
            "{\"type\":\"USER_INPUT\",\"content\":\"<USER_REQUEST>Check CPU</USER_REQUEST>\",\"created_at\":\"2026-12-20T10:00:00Z\"}\n",
            "{\"type\":\"PLANNER_RESPONSE\",\"model\":\"gemini-3-pro\",\"input_tokens\":500,\"output_tokens\":80,\"tool_calls\":[{\"name\":\"run_command\",\"args\":{\"CommandLine\":\"top\"}}],\"created_at\":\"2026-12-20T10:00:02Z\"}\n"
        );
        let agy_c2 = concat!(
            "{\"type\":\"GENERIC\",\"exit_code\":0,\"content\":\"PID 123 160%\",\"created_at\":\"2026-12-20T10:00:04Z\"}\n",
            "{\"type\":\"PLANNER_RESPONSE\",\"model\":\"gemini-3-pro\",\"input_tokens\":700,\"output_tokens\":90,\"content\":\"Found the hotspot.\",\"created_at\":\"2026-12-20T10:00:06Z\"}\n",
            "{\"type\":\"USER_INPUT\",\"content\":\"Fix it\",\"created_at\":\"2026-12-20T10:00:10Z\"}\n",
            "{\"type\":\"PLANNER_RESPONSE\",\"model\":\"gemini-3-pro\",\"content\":\"Fixed!\",\"created_at\":\"2026-12-20T10:00:12Z\"}\n"
        );
        let agy_full = format!("{agy_c1}{agy_c2}");
        let expected_agy = parse_transcript(
            AgentKind::Agy,
            "s1",
            "/tmp/agy.jsonl",
            "Agy",
            &agy_full,
            agy_full.len() as u64,
            false,
        );
        let mut inc_agy =
            IncrementalTranscriptParser::new(AgentKind::Agy, agy_c1).expect("agy incremental");
        inc_agy.feed_chunk(agy_c2);
        let actual_agy =
            inc_agy.build_snapshot("s1", "/tmp/agy.jsonl", "Agy", agy_full.len() as u64, false);
        assert_eq!(actual_agy, expected_agy);

        // 2. Claude Code split across duplicate message chunk + tool result
        let claude_c1 = concat!(
            "{\"type\":\"user\",\"timestamp\":\"2026-12-20T10:00:00Z\",\"cwd\":\"/tmp/repo\",\"message\":{\"role\":\"user\",\"content\":\"Profile app\"}}\n",
            "{\"type\":\"assistant\",\"timestamp\":\"2026-12-20T10:00:02Z\",\"message\":{\"id\":\"m1\",\"model\":\"claude-opus-4-6\",\"usage\":{\"input_tokens\":100,\"output_tokens\":20},\"content\":[{\"type\":\"text\",\"text\":\"Checking...\"},{\"type\":\"tool_use\",\"id\":\"tu1\",\"name\":\"Bash\",\"input\":{\"command\":\"ps\"}}]}}\n"
        );
        let claude_c2 = concat!(
            "{\"type\":\"assistant\",\"timestamp\":\"2026-12-20T10:00:03Z\",\"message\":{\"id\":\"m1\",\"model\":\"claude-opus-4-6\",\"content\":[{\"type\":\"text\",\"text\":\"Checking...\"},{\"type\":\"tool_use\",\"id\":\"tu1\",\"name\":\"Bash\",\"input\":{\"command\":\"ps\"}}]}}\n",
            "{\"type\":\"user\",\"timestamp\":\"2026-12-20T10:00:04Z\",\"message\":{\"role\":\"user\",\"content\":[{\"type\":\"tool_result\",\"tool_use_id\":\"tu1\",\"content\":\"ok\"}]}}\n",
            "{\"type\":\"assistant\",\"timestamp\":\"2026-12-20T10:00:06Z\",\"message\":{\"id\":\"m2\",\"model\":\"claude-opus-4-6\",\"content\":[{\"type\":\"text\",\"text\":\"All clear.\"}]}}\n"
        );
        let claude_full = format!("{claude_c1}{claude_c2}");
        let expected_claude = parse_transcript(
            AgentKind::Claude,
            "s2",
            "/tmp/claude.jsonl",
            "Claude",
            &claude_full,
            claude_full.len() as u64,
            false,
        );
        let mut inc_claude = IncrementalTranscriptParser::new(AgentKind::Claude, claude_c1)
            .expect("claude incremental");
        inc_claude.feed_chunk(claude_c2);
        let actual_claude = inc_claude.build_snapshot(
            "s2",
            "/tmp/claude.jsonl",
            "Claude",
            claude_full.len() as u64,
            false,
        );
        assert_eq!(actual_claude, expected_claude);

        // 3. Codex split across duplicate user_message + response_item + final agent_message
        let codex_c1 = concat!(
            "{\"type\":\"session_meta\",\"timestamp\":\"2026-12-20T10:00:00Z\",\"payload\":{\"cwd\":\"/tmp/repo\",\"model\":\"gpt-5.4\"}}\n",
            "{\"type\":\"event_msg\",\"timestamp\":\"2026-12-20T10:00:01Z\",\"payload\":{\"type\":\"user_message\",\"message\":\"Run tests\"}}\n"
        );
        let codex_c2 = concat!(
            "{\"type\":\"event_msg\",\"timestamp\":\"2026-12-20T10:00:02Z\",\"payload\":{\"type\":\"user_message\",\"message\":\"Run tests\"}}\n",
            "{\"type\":\"event_msg\",\"timestamp\":\"2026-12-20T10:00:05Z\",\"payload\":{\"type\":\"agent_message\",\"message\":\"Tests passed.\"}}\n"
        );
        let codex_full = format!("{codex_c1}{codex_c2}");
        let expected_codex = parse_transcript(
            AgentKind::Codex,
            "s3",
            "/tmp/codex.jsonl",
            "Codex",
            &codex_full,
            codex_full.len() as u64,
            false,
        );
        let mut inc_codex = IncrementalTranscriptParser::new(AgentKind::Codex, codex_c1)
            .expect("codex incremental");
        inc_codex.feed_chunk(codex_c2);
        let actual_codex = inc_codex.build_snapshot(
            "s3",
            "/tmp/codex.jsonl",
            "Codex",
            codex_full.len() as u64,
            false,
        );
        assert_eq!(actual_codex, expected_codex);

        // Verify truncate_preview boundary with UTF-8
        assert_eq!(truncate_preview("  你好世界abc  ", 4), "你好世界…");
        assert_eq!(truncate_preview("abcd", 4), "abcd");
        assert_eq!(first_line_truncated("hello world", 5), "hell…");
    }

    #[test]
    fn stable_turn_ids_and_incremental_prepend_match_full_parse() {
        let earlier = concat!(
            "{\"type\":\"USER_INPUT\",\"content\":\"ok\"}\n",
            "{\"type\":\"PLANNER_RESPONSE\",\"content\":\"first reply\"}\n",
            "{\"type\":\"USER_INPUT\",\"content\":\"Check files\",\"created_at\":\"2026-12-20T10:00:00Z\"}\n",
            "{\"type\":\"PLANNER_RESPONSE\",\"content\":\"Checked.\",\"created_at\":\"2026-12-20T10:00:02Z\"}\n"
        );
        let tail = concat!(
            "{\"type\":\"USER_INPUT\",\"content\":\"Fix bug\",\"created_at\":\"2026-12-20T10:01:00Z\"}\n",
            "{\"type\":\"PLANNER_RESPONSE\",\"content\":\"Fixed.\",\"created_at\":\"2026-12-20T10:01:05Z\"}\n",
            "{\"type\":\"USER_INPUT\",\"content\":\"ok\"}\n",
            "{\"type\":\"PLANNER_RESPONSE\",\"content\":\"latest reply\"}\n"
        );
        let full = format!("{earlier}{tail}");

        let mut inc = IncrementalTranscriptParser::new(AgentKind::Agy, tail).expect("agy inc");
        let snap_tail = inc.build_snapshot("s1", "/tmp/t.jsonl", "Agy", tail.len() as u64, false);
        assert_eq!(snap_tail.turns.len(), 2);
        let tail_fix_id = snap_tail.turns[0].id.clone();
        let tail_ok_id = snap_tail.turns[1].id.clone();

        inc.prepend_chunk(earlier);
        let snap_prepended =
            inc.build_snapshot("s1", "/tmp/t.jsonl", "Agy", full.len() as u64, false);
        let snap_full =
            parse_transcript(AgentKind::Agy, "s1", "/tmp/t.jsonl", "Agy", &full, full.len() as u64, false);

        assert_eq!(snap_prepended.turns.len(), 4);
        assert_eq!(snap_prepended.turns[2].id, tail_fix_id);
        assert_eq!(snap_prepended.turns[3].id, tail_ok_id);
        assert_ne!(snap_prepended.turns[0].id, snap_prepended.turns[3].id);
        assert_eq!(snap_prepended, snap_full);
    }

    #[test]
    fn extract_image_refs_from_markdown_finds_md_images_and_file_links() {
        let md = concat!(
            "Here is the mockup:\n",
            "![Dark Compare](/tmp/sidebar_cpu_mem_dark_compare.png)\n",
            "Also see [light preview](file:///Users/zfu/Desktop/light%20shot%20(1).png) and [docs](https://example.com/guide).\n",
            "```\n![ignored inside code](/tmp/ignored.png)\n```\n",
            "Raw path: /var/tmp/raw_capture.webp\n"
        );
        let refs = extract_image_refs_from_markdown(md);
        let paths: Vec<&str> = refs.iter().map(|r| r.path.as_str()).collect();
        assert_eq!(
            paths,
            vec![
                "/tmp/sidebar_cpu_mem_dark_compare.png",
                "/Users/zfu/Desktop/light shot (1).png",
                "/var/tmp/raw_capture.webp",
            ]
        );
    }

    #[test]
    fn parses_agy_orchestrator_transcript_model_and_thinking_level() {
        let raw = concat!(
            "{\"type\":\"USER_INPUT\",\"content\":\"Fix bug\"}\n",
            "{\"type\":\"PLANNER_RESPONSE\",\"model\":\"gemini-4-neon-xhigh\",\"content\":\"Planning...\"}\n",
            "{\"type\":\"SYSTEM_MESSAGE\",\"content\":\"Plan mode is off: this turn runs on the execution model.\"}\n",
            "{\"type\":\"PLANNER_RESPONSE\",\"model\":\"gemini-4-neon-xhigh\",\"content\":\"Done.\"}\n"
        );
        let snap = parse_transcript(
            AgentKind::Agy,
            "orch-1",
            "/tmp/orch.jsonl",
            "Agy",
            raw,
            raw.len() as u64,
            false,
        );
        assert_eq!(snap.model.as_deref(), Some("Orchestrator (Neon)"));
        let usage = snap.usage.expect("usage summary");
        assert_eq!(usage.model.as_deref(), Some("Orchestrator (Neon)"));
        assert_eq!(usage.thinking_level.as_deref(), Some("XHigh"));
    }

    #[test]
    fn filters_claude_task_notification_synthetic_user_messages() {
        let raw = concat!(
            "{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"Run build in background\"}}\n",
            "{\"type\":\"assistant\",\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"Started background build.\"}]}}\n",
            "{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"<task-notification>\\n<task-id>b123</task-id>\\n<status>completed</status>\\n<summary>Build finished</summary>\\n</task-notification>\\nRead the output file to retrieve the result: /tmp/out.log\"}}\n",
            "{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":[{\"type\":\"text\",\"text\":\"<task-notification><status>completed</status></task-notification>\"}]}}\n",
            "{\"type\":\"assistant\",\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"Build succeeded!\"}]}}\n",
            "{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"Why did <task-notification> show up?\"}}\n"
        );
        let snap = parse_transcript(
            AgentKind::Claude,
            "claude-tn",
            "/tmp/claude-tn.jsonl",
            "Claude Code",
            raw,
            raw.len() as u64,
            false,
        );
        assert_eq!(snap.turns.len(), 2);
        assert_eq!(snap.turns[0].user_text, "Run build in background");
        assert_eq!(snap.turns[0].final_response.as_deref(), Some("Build succeeded!"));
        assert_eq!(snap.turns[1].user_text, "Why did <task-notification> show up?");
    }

    #[test]
    fn preserves_multi_message_agy_replies_and_promotes_buried_substantive_reports() {
        // Case 1: Post-tool substantive report followed by SYSTEM_MESSAGE and a brief follow-up,
        // while an earlier short status note stays in timeline (not duplicated into final_response).
        let report_1 = format!(
            "### 根因\n\n两阶段热替换引入了死循环问题，下面列出详细排查过程与修改方案：\n- 第一点：{}\n- 第二点：验证通过。",
            "详细日志分析与定位过程".repeat(12)
        );
        let case1_raw = format!(
            concat!(
                "{{\"step_index\":0,\"type\":\"USER_INPUT\",\"content\":\"<USER_REQUEST>查查播放问题</USER_REQUEST>\"}}\n",
                "{{\"step_index\":1,\"type\":\"PLANNER_RESPONSE\",\"tool_calls\":[{{\"name\":\"run_command\",\"args\":{{\"CommandLine\":\"ls\"}}}}]}}\n",
                "{{\"step_index\":2,\"type\":\"GENERIC\",\"status\":\"DONE\",\"exit_code\":0,\"content\":\"ok\"}}\n",
                "{{\"step_index\":3,\"type\":\"PLANNER_RESPONSE\",\"content\":\"正在构建并重启容器，稍等结果。\"}}\n",
                "{{\"step_index\":4,\"type\":\"SYSTEM_MESSAGE\",\"content\":\"Task completed\"}}\n",
                "{{\"step_index\":5,\"type\":\"PLANNER_RESPONSE\",\"content\":{}}}\n",
                "{{\"step_index\":6,\"type\":\"SYSTEM_MESSAGE\",\"content\":\"ssh zgo done\"}}\n",
                "{{\"step_index\":7,\"type\":\"PLANNER_RESPONSE\",\"content\":\"ssh zgo 也已同步更新启动完成。\"}}\n"
            ),
            serde_json::to_string(&report_1).unwrap()
        );
        let snap1 = parse_transcript(
            AgentKind::Agy,
            "agy-1",
            "/tmp/agy-1.jsonl",
            "Agy",
            &case1_raw,
            case1_raw.len() as u64,
            false,
        );
        assert_eq!(snap1.turns.len(), 1);
        let reply1 = snap1.turns[0].final_response.as_deref().unwrap();
        assert!(reply1.contains("### 根因"), "missing main report: {reply1}");
        assert!(
            reply1.ends_with("ssh zgo 也已同步更新启动完成。"),
            "missing follow-up: {reply1}"
        );
        assert!(
            !reply1.contains("正在构建并重启容器"),
            "short transient status note should remain in timeline: {reply1}"
        );
        let note_texts1: Vec<&str> = snap1.turns[0]
            .timeline
            .iter()
            .filter_map(|b| match b {
                TimelineBlock::AgentNote { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(note_texts1, vec!["正在构建并重启容器，稍等结果。"]);

        // Case 2: Substantive pre-tool report + SYSTEM_MESSAGE + trailing verification tool + brief follow-up.
        let report_2 = format!("### 验证报告\n\n{}", "详细测试与对比数据已确认正常。".repeat(25));
        let case2_raw = format!(
            concat!(
                "{{\"step_index\":0,\"type\":\"USER_INPUT\",\"content\":\"<USER_REQUEST>部署并验证</USER_REQUEST>\"}}\n",
                "{{\"step_index\":1,\"type\":\"PLANNER_RESPONSE\",\"tool_calls\":[{{\"name\":\"run_command\",\"args\":{{\"CommandLine\":\"deploy\"}}}}]}}\n",
                "{{\"step_index\":2,\"type\":\"GENERIC\",\"status\":\"DONE\",\"exit_code\":0,\"content\":\"ok\"}}\n",
                "{{\"step_index\":3,\"type\":\"PLANNER_RESPONSE\",\"content\":{}}}\n",
                "{{\"step_index\":4,\"type\":\"SYSTEM_MESSAGE\",\"content\":\"Task completed\"}}\n",
                "{{\"step_index\":5,\"type\":\"PLANNER_RESPONSE\",\"tool_calls\":[{{\"name\":\"run_command\",\"args\":{{\"CommandLine\":\"curl /health\"}}}}]}}\n",
                "{{\"step_index\":6,\"type\":\"GENERIC\",\"status\":\"DONE\",\"exit_code\":0,\"content\":\"ok\"}}\n",
                "{{\"step_index\":7,\"type\":\"PLANNER_RESPONSE\",\"content\":\"ssh rn 也已完成上线验证。\"}}\n"
            ),
            serde_json::to_string(&report_2).unwrap()
        );
        let snap2 = parse_transcript(
            AgentKind::Agy,
            "agy-2",
            "/tmp/agy-2.jsonl",
            "Agy",
            &case2_raw,
            case2_raw.len() as u64,
            false,
        );
        let reply2 = snap2.turns[0].final_response.as_deref().unwrap();
        assert!(reply2.starts_with("### 验证报告"), "got: {reply2}");
        assert!(reply2.ends_with("ssh rn 也已完成上线验证。"), "got: {reply2}");
        assert!(
            !snap2.turns[0]
                .timeline
                .iter()
                .any(|b| matches!(b, TimelineBlock::AgentNote { text, .. } if text.contains("验证报告"))),
            "promoted report must be removed from timeline to avoid duplication"
        );

        // When in_progress = true with NO trailing text after the trailing tool, do NOT prematurely promote.
        let report_3 = format!("### 中间结论\n\n{}", "分析过程与原因说明。".repeat(30));
        let case3_raw = format!(
            concat!(
                "{{\"step_index\":0,\"type\":\"USER_INPUT\",\"content\":\"<USER_REQUEST>继续排查</USER_REQUEST>\"}}\n",
                "{{\"step_index\":1,\"type\":\"PLANNER_RESPONSE\",\"content\":{}}}\n",
                "{{\"step_index\":2,\"type\":\"PLANNER_RESPONSE\",\"tool_calls\":[{{\"name\":\"run_command\",\"args\":{{\"CommandLine\":\"tail -f\"}}}}]}}\n",
                "{{\"step_index\":3,\"type\":\"GENERIC\",\"status\":\"DONE\",\"exit_code\":0,\"content\":\"ok\"}}\n"
            ),
            serde_json::to_string(&report_3).unwrap()
        );
        let snap3_working = parse_transcript(
            AgentKind::Agy,
            "agy-3",
            "/tmp/agy-3.jsonl",
            "Agy",
            &case3_raw,
            case3_raw.len() as u64,
            true,
        );
        assert!(
            snap3_working.turns[0].final_response.is_none(),
            "must not prematurely promote while in_progress"
        );

        // Case 3: Once finished (in_progress = false) with zero post-tool text, promote the substantive report.
        let snap3_done = parse_transcript(
            AgentKind::Agy,
            "agy-3",
            "/tmp/agy-3.jsonl",
            "Agy",
            &case3_raw,
            case3_raw.len() as u64,
            false,
        );
        assert!(snap3_done.turns[0]
            .final_response
            .as_deref()
            .unwrap()
            .starts_with("### 中间结论"));
    }
}
