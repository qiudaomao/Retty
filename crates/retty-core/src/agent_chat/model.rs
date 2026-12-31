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
    Omp,
    Pi,
    #[serde(rename = "opencode", alias = "open_code")]
    OpenCode,
    #[serde(rename = "hermes", alias = "hermes_agent")]
    Hermes,
    Unknown,
}

impl AgentKind {
    pub fn as_str(self) -> &'static str {
        match self {
            AgentKind::Claude => "claude",
            AgentKind::Codex => "codex",
            AgentKind::Agy => "agy",
            AgentKind::Omp => "omp",
            AgentKind::Pi => "pi",
            AgentKind::OpenCode => "opencode",
            AgentKind::Hermes => "hermes",
            AgentKind::Unknown => "unknown",
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            AgentKind::Claude => "Claude Code",
            AgentKind::Codex => "Codex",
            AgentKind::Agy => "Antigravity",
            AgentKind::Omp => "Oh My Pi",
            AgentKind::Pi => "Pi",
            AgentKind::OpenCode => "OpenCode",
            AgentKind::Hermes => "Hermes",
            AgentKind::Unknown => "Agent",
        }
    }

    pub fn glyph_key(self) -> &'static str {
        match self {
            AgentKind::Claude => "claude",
            AgentKind::Codex => "codex",
            AgentKind::Agy => "antigravity",
            AgentKind::Omp | AgentKind::Pi => "pi",
            AgentKind::OpenCode => "opencode",
            AgentKind::Hermes => "hermes",
            AgentKind::Unknown => "terminal",
        }
    }

    pub fn parse_hint(raw: &str) -> Self {
        let low = raw.trim().to_ascii_lowercase();
        if low.is_empty() {
            return AgentKind::Unknown;
        }
        let base = low
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or(&low)
            .split_whitespace()
            .next()
            .unwrap_or(&low);
        let base = base.strip_suffix(".exe").unwrap_or(base);
        if low.contains("claude") {
            AgentKind::Claude
        } else if low.contains("codex") {
            AgentKind::Codex
        } else if base == "agy"
            || low.contains("antigravity")
            || low.ends_with("/agy")
            || low.ends_with("\\agy")
            || low.starts_with("agy ")
        {
            AgentKind::Agy
        } else if base == "opencode"
            || base.starts_with("opencode-")
            || base.starts_with("opencode_")
            || low.contains("opencode")
        {
            AgentKind::OpenCode
        } else if base == "hermes"
            || base == "hermes-agent"
            || base == "hermes_agent"
            || base == "hermes-cli"
            || base == "hermes_cli"
            || low.ends_with("/hermes")
            || low.ends_with("\\hermes")
            || low.starts_with("hermes ")
            || low.contains("hermes-agent")
            || low.contains("hermes_cli")
            || low.contains("/.hermes/")
            || low.contains("\\.hermes\\")
            || low == "herdr:hermes"
        {
            AgentKind::Hermes
        } else if base == "omp"
            || low.contains("oh-my-pi")
            || low.contains("oh my pi")
            || low.ends_with("/omp")
            || low.ends_with("\\omp")
            || low.starts_with("omp ")
            || low.starts_with("omp/")
            || low.contains("/.omp/")
            || low.contains("\\.omp\\")
            || low == "herdr:omp"
        {
            AgentKind::Omp
        } else if base == "pi"
            || base == "pi-coding-agent"
            || low.contains("pi-coding-agent")
            || low.ends_with("/pi")
            || low.ends_with("\\pi")
            || low.starts_with("pi ")
            || low.starts_with("π ")
            || low == "π"
            || low.contains("/.pi/")
            || low.contains("\\.pi\\")
            || low == "herdr:pi"
        {
            AgentKind::Pi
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
    #[serde(default)]
    pub fingerprint_hits: u32,
    #[serde(default)]
    pub exact_match: bool,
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

/// A subscription rate-limit / quota window (e.g. Claude Pro/Max `5h` / `7d`, Codex Plus/Pro `5h` / `Weekly`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuotaWindow {
    pub label: String,
    /// Percentage used in `0..=100`.
    pub used_percent: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reset_hint: Option<String>,
}

/// Compact context, token, and subscription account quota summary rendered in the bottom Chat bar.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentUsageSummary {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Active thinking / reasoning effort level (e.g. `"Off"`, `"Minimal"`, `"Low"`, `"Medium"`, `"High"`, `"XHigh"`, `"Max"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking_level: Option<String>,
    /// Active interaction/permission mode badge when present (e.g. `"Plan"`, `"Accept Edits"`, `"Bypass"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode_label: Option<String>,
    /// Subscription plan badge when detected (e.g. `"Max"`, `"Pro"`, `"Plus"`, `"Team"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_label: Option<String>,
    /// Latest turn context size (input + cache_read + cache_creation tokens).
    #[serde(default)]
    pub context_tokens: u64,
    /// Context window capacity in tokens (e.g. 200_000 or 1_000_000) when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u64>,
    /// Percentage of context window currently used (`0..=100`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_percent: Option<u8>,
    /// Cumulative input + cache tokens across the loaded transcript.
    #[serde(default)]
    pub total_input_tokens: u64,
    /// Cumulative output tokens across the loaded transcript.
    #[serde(default)]
    pub total_output_tokens: u64,
    /// Optional formatted cost string (e.g. `"$1.24"`) when reported by the agent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_label: Option<String>,
    /// Subscription rate-limit / quota windows (e.g. `5h`, `7d`).
    #[serde(default)]
    pub quota_windows: Vec<QuotaWindow>,
}

impl AgentUsageSummary {
    pub fn is_empty(&self) -> bool {
        self.model.is_none()
            && self.thinking_level.is_none()
            && self.mode_label.is_none()
            && self.plan_label.is_none()
            && self.context_tokens == 0
            && self.context_percent.is_none()
            && self.total_input_tokens == 0
            && self.total_output_tokens == 0
            && self.cost_label.is_none()
            && self.quota_windows.is_empty()
    }
}

/// Behavior category for agent `/commands` dispatched from Chat mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SlashCommandKind {
    /// Prompt-style command that runs as a conversation turn (e.g. `/plan`, `/review`, `/goal`).
    Prompt,
    /// Interactive TUI picker or terminal-only status output (e.g. `/model`, `/resume`, `/cost`, `/status`).
    Interactive,
    /// Resets/starts a new transcript session (e.g. `/clear`, `/new`).
    SessionReset,
    /// Exits the running agent CLI back to the shell (e.g. `/exit`, `/quit`).
    Exit,
}

/// Autocomplete metadata for a built-in agent `/command`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlashCommandSpec {
    pub command: &'static str,
    pub description: &'static str,
    pub kind: SlashCommandKind,
    pub args_hint: Option<&'static str>,
}

/// One interactive option inside a structured agent permission/approval card.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentApprovalOption {
    /// Human-readable short button label (e.g. "Allow once", "Always allow", "Reject").
    pub label: String,
    /// Quick-input token dispatched to the PTY when selected (e.g. `"enter"`, `"1"`, `"2"`, `"3"`, `"yes"`, `"no"`, `"esc"`).
    pub input_seq: String,
    /// Semantic styling hint: `"approve"`, `"allow_session"`, `"reject"`, or `"neutral"`.
    pub style: String,
}

/// Structured pending permission / tool approval card extracted from the live VT prompt
/// and/or the latest unreturned tool call in the transcript when the agent is `blocked`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentPendingApproval {
    /// Tool or action kind (e.g. `"Bash"`, `"Edit"`, `"Write"`, `"MCP"`, `"Approval"`).
    pub tool_name: String,
    /// Short headline describing what is being approved (e.g. file path or question).
    pub summary: String,
    /// Optional command or structured arguments preview.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command_preview: Option<String>,
    /// Optional target file path for file edits/writes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_path: Option<String>,
    /// Optional unified diff preview (`+`/`-`/`@@` lines) for file edits/patches.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff_preview: Option<String>,
    /// Interactive 1-tap approval choices parsed from the prompt.
    #[serde(default)]
    pub options: Vec<AgentApprovalOption>,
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
    /// Compact context, token, and subscription account quota summary for the bottom Chat bar.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<AgentUsageSummary>,
    /// Preserved live VT screen lines (bottom rows, right-trimmed) for the inline interactive VT
    /// panel when driving `/model`, `/resume`, `/cost`, `/status`, `/permissions`, etc.
    #[serde(default)]
    pub vt_screen_lines: Vec<String>,
    /// Structured tool approval & diff card when the agent is currently `blocked` waiting for confirmation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_approval: Option<AgentPendingApproval>,
    /// True when the loaded transcript window covers only the recent tail of a larger file
    /// and older turns can be loaded asynchronously on demand.
    #[serde(default)]
    pub has_earlier_history: bool,
    /// Approximate byte offset from the start of the transcript file that was skipped on fast tail load.
    #[serde(default)]
    pub earlier_bytes: u64,
}

/// A reasoning / thinking effort variant available for a model or agent.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentModelEffortVariant {
    /// Human-readable effort label (e.g. `"Low"`, `"Medium"`, `"High"`, `"XHigh"`, `"Max"`, `"Off"`).
    pub label: String,
    /// Canonical lowercase effort argument (e.g. `"low"`, `"medium"`, `"high"`, `"xhigh"`, `"max"`, `"none"`).
    pub effort: String,
    /// Optional exact model ID to pass to `/model <id>` when selecting this effort variant
    /// (used by Antigravity `agy` where e.g. `Gemini Neon` + `XHigh` maps to `gemini-4-neon-xhigh`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
}

/// A selectable model option surfaced by the graphical Chat Mode model picker.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentModelOption {
    /// Primary model identifier passed when switching (e.g. `gemini-4-neon-high`, `sonnet`, `gpt-5.6-terra`).
    pub id: String,
    /// Human-readable label displayed in the UI (e.g. `Gemini Neon`, `Orchestrator (Neon)`, `Claude Opus 5.5`).
    pub label: String,
    /// Optional section/provider group heading (e.g. `"Antigravity"`, `"magpie"`, `"Built-in"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    /// Optional short subtitle or metadata (e.g. `"via magpie"`, `"1M ctx"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Per-model effort variants (e.g. `agy` family efforts, `codex` supported_reasoning_levels, `omp` thinking.efforts).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub effort_variants: Vec<AgentModelEffortVariant>,
    /// Optional default effort level (lowercase) for this model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_effort: Option<String>,
}

/// Normalized catalog of available models & effort levels for an agent on a host.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentModelCatalog {
    pub agent: AgentKind,
    /// True when selecting a model switches directly in the background without popping up an inline terminal.
    pub supports_direct_switch: bool,
    /// Optional default/configured model ID or label read from host config.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_model: Option<String>,
    /// Selectable models (grouped/deduped cleanly).
    #[serde(default)]
    pub models: Vec<AgentModelOption>,
    /// Standalone effort choices for the Thinking/Effort pill.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub effort_options: Vec<AgentModelEffortVariant>,
}

impl Default for AgentModelCatalog {
    fn default() -> Self {
        Self {
            agent: AgentKind::Unknown,
            supports_direct_switch: false,
            current_model: None,
            models: Vec::new(),
            effort_options: Vec::new(),
        }
    }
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
                supports_model_switch: true,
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
