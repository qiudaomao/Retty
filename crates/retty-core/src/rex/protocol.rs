#![allow(dead_code)]
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const API_REVISION: u32 = 7;
pub const CONTROL_PROTOCOL: &str = "rex.control.v1";
pub const TERMINAL_SUBPROTOCOL: &str = "rex.data.terminal.v1";
pub const TERMINAL_CREATOR: &str = "com.superlogical.terminal";
pub const SHELL_FLAVOR: &str = "com.superlogical.terminal.shell";

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSummary {
    pub session_id: String,
    #[serde(default)]
    pub label: String,
    /// Optional subtle protocol sync badge shown in the sidebar (e.g. `"sheprd"` for
    /// `herdr-core` sessions synced to `sheprd.spaces`; `None` for official `herdr-app` / Rex).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sync_tag: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct ClientInfo {
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub platform: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub label: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct ClientRecord {
    pub client_id: String,
    #[serde(default)]
    pub info: Option<ClientInfo>,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct ClientListResult {
    #[serde(default)]
    pub clients: Vec<ClientRecord>,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct SessionList {
    #[serde(default)]
    pub sessions: Vec<SessionSummary>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LayoutSplit {
    #[serde(default = "default_dir")]
    pub direction: String,
    #[serde(default = "default_ratio")]
    pub ratio: f64,
    pub before: Box<LayoutNode>,
    pub after: Box<LayoutNode>,
}

fn default_dir() -> String {
    "horizontal".to_string()
}

fn default_ratio() -> f64 {
    0.5
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LayoutNode {
    #[serde(default = "default_rect")]
    pub rect: Vec<f64>,
    #[serde(default)]
    pub split_id: Option<String>,
    #[serde(default)]
    pub block_id: Option<String>,
    #[serde(default)]
    pub split: Option<LayoutSplit>,
}

fn default_rect() -> Vec<f64> {
    vec![0.0, 0.0, 1.0, 1.0]
}

impl LayoutNode {
    pub fn leaves(&self) -> Vec<(String, Vec<f64>)> {
        if let Some(split) = &self.split {
            let mut out = split.before.leaves();
            out.extend(split.after.leaves());
            out
        } else if let Some(bid) = &self.block_id {
            vec![(bid.clone(), self.rect.clone())]
        } else {
            Vec::new()
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockInfo {
    pub block_id: String,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub creator_name: Option<String>,
    #[serde(default)]
    pub flavor: Option<String>,
    #[serde(default)]
    pub host_id: Option<String>,
    #[serde(default)]
    pub owner: Option<String>,
}

impl BlockInfo {
    pub fn is_terminal(&self) -> bool {
        match self.creator_name.as_deref() {
            None => true,
            Some(c) => c == TERMINAL_CREATOR,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Layer {
    #[serde(default)]
    pub layer_id: Option<String>,
    #[serde(default = "default_layer_kind")]
    pub kind: String,
    #[serde(default)]
    pub state: Option<String>,
    #[serde(default = "default_rect")]
    pub bounds: Vec<f64>,
    #[serde(default)]
    pub layout: Option<LayoutNode>,
    #[serde(default)]
    pub blocks: Vec<BlockInfo>,
}

impl Layer {
    pub fn is_tiled(&self) -> bool {
        self.kind == "tiled"
    }

    pub fn is_floating(&self) -> bool {
        !self.is_tiled()
    }

    pub fn is_minimized(&self) -> bool {
        self.state.as_deref() == Some("minimized")
    }

    pub fn normalized_bounds(&self) -> [f64; 4] {
        let x = self.bounds.first().copied().unwrap_or(0.15).clamp(0.0, 0.85);
        let y = self.bounds.get(1).copied().unwrap_or(0.12).clamp(0.0, 0.85);
        let w = self.bounds.get(2).copied().unwrap_or(0.70).clamp(0.18, 1.0 - x);
        let h = self.bounds.get(3).copied().unwrap_or(0.72).clamp(0.18, 1.0 - y);
        [x, y, w, h]
    }
}

fn default_layer_kind() -> String {
    "tiled".to_string()
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct WindowView {
    pub window_id: String,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub focused_block_id: Option<String>,
    #[serde(default)]
    pub zoomed_block_id: Option<String>,
    #[serde(default)]
    pub layers: Vec<Layer>,
}

impl WindowView {
    pub fn blocks(&self) -> Vec<&BlockInfo> {
        self.layers.iter().flat_map(|l| l.blocks.iter()).collect()
    }

    pub fn terminal_blocks(&self) -> Vec<&BlockInfo> {
        self.blocks().into_iter().filter(|b| b.is_terminal()).collect()
    }

    pub fn tiled_layer(&self) -> Option<&Layer> {
        self.layers.iter().find(|l| l.is_tiled())
    }

    pub fn tiled_layout(&self) -> Option<&LayoutNode> {
        self.tiled_layer()
            .and_then(|l| l.layout.as_ref())
            .filter(|n| !n.leaves().is_empty())
    }

    pub fn floating_layers(&self) -> Vec<&Layer> {
        self.layers
            .iter()
            .filter(|l| l.is_floating() && !l.is_minimized() && !l.blocks.is_empty())
            .collect()
    }

    pub fn layer_of_block(&self, block_id: &str) -> Option<&Layer> {
        self.layers
            .iter()
            .find(|l| l.blocks.iter().any(|b| b.block_id == block_id))
    }

    pub fn is_block_floating(&self, block_id: &str) -> bool {
        self.layer_of_block(block_id).is_some_and(Layer::is_floating)
    }

    pub fn first_tiled_block_id(&self) -> Option<String> {
        self.tiled_layer()
            .and_then(|l| l.blocks.iter().find(|b| b.is_terminal()))
            .map(|b| b.block_id.clone())
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SessionView {
    #[serde(default)]
    pub revision: i64,
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub active_window_id: Option<String>,
    #[serde(default)]
    pub windows: Vec<WindowView>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct AttachResult {
    pub view: SessionView,
}

#[derive(Clone, Debug, Deserialize)]
pub struct AttachedSession {
    pub session: SessionSummary,
    pub view: SessionView,
}

#[derive(Clone, Debug, Deserialize)]
pub struct BootstrapResult {
    pub client_id: String,
    #[serde(default)]
    pub attached_sessions: Vec<AttachedSession>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProgramStatusOwner {
    #[serde(default)]
    pub pid: i32,
    #[serde(default)]
    pub name: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProgramStatus {
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub progress: Option<i32>,
    #[serde(default)]
    pub app: Option<String>,
    #[serde(default)]
    pub effective_app: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub msg: Option<String>,
    #[serde(default)]
    pub updated_at: String,
    #[serde(default)]
    pub owner: Option<ProgramStatusOwner>,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct ProgramStatusList {
    #[serde(default)]
    pub records: Vec<ProgramStatus>,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct ProcessRef {
    #[serde(default)]
    pub pid: i32,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub invoked_path: Option<String>,
    #[serde(default)]
    pub argv0: Option<String>,
    #[serde(default)]
    pub script: Option<String>,
    #[serde(default)]
    pub cwd: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct ProcessResult {
    #[serde(default)]
    pub foreground: Option<ProcessRef>,
    #[serde(default)]
    pub child: Option<ProcessRef>,
    #[serde(default)]
    pub ancestors: Vec<ProcessRef>,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct TitleResult {
    #[serde(default)]
    pub title: String,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct PwdResult {
    #[serde(default)]
    pub pwd: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct TicketResult {
    pub ticket: String,
    #[serde(default)]
    pub expires_in_ms: u64,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct RemoteHost {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub endpoints: Vec<String>,
    #[serde(default)]
    pub icon: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct RemoteHostList {
    #[serde(default)]
    pub hosts: Vec<RemoteHost>,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct RexErrorBody {
    #[serde(default)]
    pub code: String,
    #[serde(default)]
    pub message: String,
    #[serde(default)]
    pub status: u16,
}

#[derive(Clone, Debug)]
pub struct Welcome {
    pub client_id: Option<String>,
    pub reconnect_token: Option<String>,
    pub resumed: bool,
}

#[derive(Clone, Debug)]
pub struct ControlEvent {
    pub seq: i64,
    pub payload: Value,
}

pub fn status_rank(state: &str) -> u8 {
    match state {
        "blocked" => 4,
        "error" => 3,
        "working" => 2,
        "done" => 1,
        _ => 0,
    }
}
