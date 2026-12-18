//! Normalized, frontend-agnostic data model for Retty's native Agent Chat UI.
//!
//! Shared across Desktop (GPUI), iOS (SwiftUI), and Android (Jetpack Compose),
//! and decoupled from the underlying transport (`TranscriptPty` today, `Acp` in Phase 2).

use serde::{Deserialize, Serialize};

/// Supported AI coding agent kinds for native chat rendering.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentKind {
    Claude,
    Codex,
    Agy,
    Unknown,
}

impl AgentKind {
    pub fn as_str(self) -> &'static str {
        match self {
            AgentKind::Claude => "claude",
            AgentKind::Codex => "codex",
            AgentKind::Agy => "agy",
            AgentKind::Unknown => "unknown",
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            AgentKind::Claude => "Claude Code",
            AgentKind::Codex => "Codex",
            AgentKind::Agy => "Antigravity",
            AgentKind::Unknown => "Agent",
        }
    }

    pub fn glyph_key(self) -> &'static str {
        match self {
            AgentKind::Claude => "claude",
            AgentKind::Codex => "codex",
            AgentKind::Agy => "antigravity",
            AgentKind::Unknown => "terminal",
        }
    }

    pub fn parse_hint(raw: &str) -> Self {
        let low = raw.trim().to_ascii_lowercase();
        if low.is_empty() {
            return AgentKind::Unknown;
        }
        if low.contains("claude") {
            AgentKind::Claude
        } else if low.contains("codex") {
            AgentKind::Codex
        } else if low == "agy"
            || low.contains("antigravity")
            || low.ends_with("/agy")
            || low.ends_with("\\agy")
            || low.starts_with("agy ")
        {
            AgentKind::Agy
        } else {
            AgentKind::Unknown
        }
    }
}

/// Which driver currently backs an Agent Chat session.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentChatDriverKind {
    /// Phase 1: Tails on-disk CLI JSONL transcripts and sends prompts via the existing PTY.
    TranscriptPty,
    /// Phase 2: Native JSON-RPC 2.0 Agent Client Protocol (ACP) session.
    Acp,
}

/// High-level category for tool calls, used to group steps into compact summaries
/// (e.g. "Read 4 images, ran 14 commands, used 3 tools").
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolCategory {
    Command,
    ReadFile,
    WriteFile,
    ReadImage,
    Search,
    Web,
    Subagent,
    Other,
}

/// A discoverable transcript/chat session on the target host.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentSessionCandidate {
    pub id: String,
    pub agent: AgentKind,
    pub path: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    pub modified_ms: u64,
    pub file_bytes: u64,
    pub cwd_match: bool,
}

/// Reference to an image read, generated, or attached during the conversation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentImageRef {
    pub path: String,
    pub filename: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
}

/// A single normalized tool invocation + optional result.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentToolCall {
    pub id: String,
    pub name: String,
    pub category: ToolCategory,
    pub title: String,
    pub input_preview: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff_preview: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_preview: Option<String>,
    pub is_error: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timestamp_ms: Option<u64>,
}

/// Interleaved entries inside an assistant turn's collapsible work timeline.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TimelineBlock {
    StepGroup {
        id: String,
        summary: String,
        icon_kind: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        duration_secs: Option<u64>,
        tool_calls: Vec<AgentToolCall>,
        #[serde(default)]
        images: Vec<AgentImageRef>,
    },
    AgentNote {
        id: String,
        text: String,
        is_thinking: bool,
    },
}

/// Rolled-up work metrics shown in the collapsible turn header
/// (e.g. "Worked 8m · 50 steps · 1 file · 14 pictures").
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnWorkSummary {
    pub duration_secs: u64,
    pub step_count: usize,
    pub files_touched: usize,
    pub images_count: usize,
    pub commands_count: usize,
    pub headline: String,
}

/// One user prompt + the agent's work timeline and final Markdown response.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentTurn {
    pub id: String,
    pub user_text: String,
    #[serde(default)]
    pub user_images: Vec<AgentImageRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_summary: Option<TurnWorkSummary>,
    #[serde(default)]
    pub timeline: Vec<TimelineBlock>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub final_response: Option<String>,
    pub in_progress: bool,
}

/// Status of a live agent task / checklist step.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentTaskStatus {
    Pending,
    InProgress,
    Done,
    Skipped,
    Failed,
}

/// A normalized checklist step / to-do / plan item reported by the agent
/// (`update_steps`, `TodoWrite`, `TaskCreate`/`TaskUpdate`, or `update_plan`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentTaskItem {
    pub id: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_form: Option<String>,
    pub status: AgentTaskStatus,
}

/// Full normalized conversation snapshot consumed by iOS, Android, and Desktop UIs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentConversationSnapshot {
    pub session_id: String,
    pub session_path: String,
    pub agent: AgentKind,
    pub driver: AgentChatDriverKind,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    pub file_bytes: u64,
    pub total_steps: usize,
    pub turns: Vec<AgentTurn>,
    #[serde(default)]
    pub available_sessions: Vec<AgentSessionCandidate>,
    /// Live cleaned tail lines from the pane's in-memory `libghostty-vt` screen while
    /// working or waiting for approval — gives real-time feedback between JSONL flushes.
    #[serde(default)]
    pub live_tail_lines: Vec<String>,
    /// Latest live task / checklist / plan items reported by the agent.
    #[serde(default)]
    pub tasks: Vec<AgentTaskItem>,
}

/// Capability flags exposed to the UI so both TranscriptPty and future ACP drivers
/// share the same composer & permission surface gracefully.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentChatCapabilities {
    pub can_send_prompt: bool,
    pub can_interrupt: bool,
    pub can_attach_files: bool,
    pub supports_structured_permissions: bool,
    pub supports_model_switch: bool,
}

impl AgentChatCapabilities {
    pub fn for_driver(driver: AgentChatDriverKind) -> Self {
        match driver {
            AgentChatDriverKind::TranscriptPty => Self {
                can_send_prompt: true,
                can_interrupt: true,
                can_attach_files: true,
                supports_structured_permissions: false,
                supports_model_switch: false,
            },
            AgentChatDriverKind::Acp => Self {
                can_send_prompt: true,
                can_interrupt: true,
                can_attach_files: true,
                supports_structured_permissions: true,
                supports_model_switch: true,
            },
        }
    }
}
