//! Cross-client compatibility for `herdr-core` layout documents:
//! - Official open-source `herdr-app` (`"herdr-app"` doc, default write target for new Retty sessions)
//! - Sheprd (`"sheprd.spaces"` doc, read + write-back ONLY for sessions initially created by Sheprd)
//! - Terminal labels (`herdr.space` / `herdr.tab` adoption, `where` location label)
//!
//! All unknown JSON keys are preserved via `#[serde(flatten)]` so forward-compatible fields
//! added by future versions of `herdr-app` or Sheprd survive round-trips untouched.

use crate::herdr::layout::{HerdrFloatingLayer, HerdrHostLayout, HerdrSession, HerdrWindow};
use crate::herdr::protocol::HcTerminal;
use crate::rex::protocol::{LayoutNode, LayoutSplit};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use uuid::Uuid;

/// Tracks which `herdr-core` document owns a Retty session so edits always write back
/// to the originating protocol (`herdr-app` by default, `sheprd.spaces` if created by Sheprd).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum HerdrSessionOrigin {
    /// Official `herdr-app` (and Herdr Mobile) `"herdr-app"` document — Retty's default for new sessions.
    HerdrApp,
    /// Sheprd `"sheprd.spaces"` document — written back ONLY for sessions originally created by Sheprd.
    Sheprd,
    /// Fallback `"Default"` session for unmapped CLI terminals or legacy `retty-layout` sessions.
    #[default]
    RettyFallback,
}

// ============================================================================
// Official `herdr-app` document schema (`"herdr-app"`)
// ============================================================================

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct HerdrAppDoc {
    #[serde(default)]
    pub spaces: Vec<HerdrAppSpace>,
    #[serde(flatten)]
    pub rest: Map<String, Value>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct HerdrAppSpace {
    pub id: String,
    pub name: String,
    pub folder: String,
    pub tabs: Vec<HerdrAppTab>,
    #[serde(flatten)]
    pub rest: Map<String, Value>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct HerdrAppTab {
    pub id: String,
    pub name: String,
    pub root: HerdrAppNode,
    #[serde(flatten)]
    pub rest: Map<String, Value>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct HerdrAppNode {
    pub id: String,
    #[serde(rename = "type")]
    pub node_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub children: Option<Vec<HerdrAppNode>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub floating: Option<Vec<Value>>,
    #[serde(flatten)]
    pub rest: Map<String, Value>,
}

impl HerdrAppNode {
    fn terminal_addr(&self) -> Option<&str> {
        if self.node_type == "block" {
            self.content
                .as_ref()
                .and_then(|c| c.get("terminal"))
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
        } else {
            None
        }
    }

    fn size_weight(&self) -> f64 {
        if let Some(sz) = &self.size {
            if let Some(w) = sz.get("weight").and_then(|v| v.as_f64()) {
                if w.is_finite() && w > 0.0 {
                    return w;
                }
            }
            if let Some(px) = sz.get("px").and_then(|v| v.as_f64()) {
                if px.is_finite() && px > 0.0 {
                    return px;
                }
            }
        }
        1.0
    }

    fn collect_pane_ids(&self, out: &mut HashMap<String, String>) {
        if let Some(addr) = self.terminal_addr() {
            if !self.id.is_empty() {
                out.insert(addr.to_string(), self.id.clone());
            }
        }
        if let Some(children) = &self.children {
            for ch in children {
                ch.collect_pane_ids(out);
            }
        }
    }

    fn has_non_terminal_blocks(&self) -> bool {
        if self.node_type == "block" {
            return self.terminal_addr().is_none();
        }
        if let Some(children) = &self.children {
            return children.iter().any(Self::has_non_terminal_blocks);
        }
        false
    }

    fn has_federated_remote_terminals(&self) -> bool {
        if let Some(addr) = self.terminal_addr() {
            return addr.contains('/');
        }
        if let Some(children) = &self.children {
            return children.iter().any(Self::has_federated_remote_terminals);
        }
        false
    }
}

// ============================================================================
// Sheprd document schema (`"sheprd.spaces"`, format: 1)
// ============================================================================

fn default_sheprd_format() -> u32 {
    1
}

fn default_sheprd_share() -> u32 {
    500
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SheprdSpacesDoc {
    #[serde(default = "default_sheprd_format")]
    pub format: u32,
    #[serde(default)]
    pub workspaces: Vec<SheprdWorkspace>,
    #[serde(default)]
    pub tabs: Vec<SheprdTab>,
    #[serde(flatten)]
    pub rest: Map<String, Value>,
}

impl Default for SheprdSpacesDoc {
    fn default() -> Self {
        Self {
            format: 1,
            workspaces: Vec::new(),
            tabs: Vec::new(),
            rest: Map::new(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SheprdWorkspace {
    pub id: String,
    pub label: String,
    pub cwd: String,
    pub custom: bool,
    #[serde(flatten)]
    pub rest: Map<String, Value>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SheprdTab {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub workspace_id: String,
    #[serde(default)]
    pub title: String,
    pub panes: SheprdPaneNode,
    #[serde(flatten)]
    pub rest: Map<String, Value>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum SheprdPaneNode {
    Terminal(String),
    Split {
        axis: String,
        first: Box<SheprdPaneNode>,
        second: Box<SheprdPaneNode>,
        #[serde(default = "default_sheprd_share")]
        share: u32,
        #[serde(flatten)]
        rest: Map<String, Value>,
    },
}

// ============================================================================
// Layout tree converters
// ============================================================================

pub fn fresh_herdr_app_id(prefix: &str) -> String {
    format!("{prefix}{}", Uuid::new_v4().simple())
}

pub fn fresh_sheprd_id(prefix: &str) -> String {
    let hex = Uuid::new_v4().simple().to_string();
    format!("{prefix}-{}", &hex[..16])
}

fn leaf_node(block_id: &str) -> LayoutNode {
    LayoutNode {
        rect: vec![0.0, 0.0, 1.0, 1.0],
        split_id: None,
        block_id: Some(block_id.to_string()),
        split: None,
    }
}

/// Recompute normalized `[x, y, w, h]` rects across a Retty `LayoutNode` tree.
pub fn recompute_layout_rects(node: &mut LayoutNode, rect: [f64; 4]) {
    node.rect = rect.to_vec();
    if let Some(split) = &mut node.split {
        let r = split.ratio.clamp(0.1, 0.9);
        let [x, y, w, h] = rect;
        if split.direction == "vertical" {
            let h1 = h * r;
            recompute_layout_rects(&mut split.before, [x, y, w, h1]);
            recompute_layout_rects(&mut split.after, [x, y + h1, w, (h - h1).max(0.0)]);
        } else {
            let w1 = w * r;
            recompute_layout_rects(&mut split.before, [x, y, w1, h]);
            recompute_layout_rects(&mut split.after, [x + w1, y, (w - w1).max(0.0), h]);
        }
    }
}

/// Convert a Sheprd `panes` tree to a Retty `LayoutNode`, pruning dead or already-claimed terminals.
pub fn sheprd_pane_to_layout(
    pane: &SheprdPaneNode,
    available: &HashSet<&str>,
) -> Option<LayoutNode> {
    let mut node = sheprd_pane_to_layout_inner(pane, available)?;
    recompute_layout_rects(&mut node, [0.0, 0.0, 1.0, 1.0]);
    Some(node)
}

fn sheprd_pane_to_layout_inner(
    pane: &SheprdPaneNode,
    available: &HashSet<&str>,
) -> Option<LayoutNode> {
    match pane {
        SheprdPaneNode::Terminal(addr) => {
            available.contains(addr.as_str()).then(|| leaf_node(addr))
        }
        SheprdPaneNode::Split {
            axis,
            first,
            second,
            share,
            ..
        } => {
            let a = sheprd_pane_to_layout_inner(first, available);
            let b = sheprd_pane_to_layout_inner(second, available);
            match (a, b) {
                (Some(before), Some(after)) => {
                    let direction = if axis.eq_ignore_ascii_case("column") {
                        "vertical"
                    } else {
                        "horizontal"
                    };
                    let ratio = ((*share as f64) / 1000.0).clamp(0.1, 0.9);
                    Some(LayoutNode {
                        rect: vec![0.0, 0.0, 1.0, 1.0],
                        split_id: Some(format!("sh-sp-{}", &Uuid::new_v4().simple().to_string()[..8])),
                        block_id: None,
                        split: Some(LayoutSplit {
                            direction: direction.to_string(),
                            ratio,
                            before: Box::new(before),
                            after: Box::new(after),
                        }),
                    })
                }
                (Some(only), None) | (None, Some(only)) => Some(only),
                (None, None) => None,
            }
        }
    }
}

/// Convert a Retty `LayoutNode` back to Sheprd's `SheprdPaneNode`.
pub fn layout_to_sheprd_pane(node: &LayoutNode) -> Option<SheprdPaneNode> {
    if let Some(split) = &node.split {
        let first = layout_to_sheprd_pane(&split.before);
        let second = layout_to_sheprd_pane(&split.after);
        match (first, second) {
            (Some(f), Some(s)) => {
                let axis = if split.direction == "vertical" {
                    "column"
                } else {
                    "row"
                };
                let share = (split.ratio.clamp(0.1, 0.9) * 1000.0).round() as u32;
                Some(SheprdPaneNode::Split {
                    axis: axis.to_string(),
                    first: Box::new(f),
                    second: Box::new(s),
                    share,
                    rest: Map::new(),
                })
            }
            (Some(only), None) | (None, Some(only)) => Some(only),
            (None, None) => None,
        }
    } else {
        node.block_id
            .as_deref()
            .filter(|s| !s.is_empty())
            .map(|s| SheprdPaneNode::Terminal(s.to_string()))
    }
}

/// Convert an official `herdr-app` `Node` tree to a Retty `LayoutNode`, pruning dead/claimed terminals.
pub fn herdr_app_node_to_layout(
    node: &HerdrAppNode,
    available: &HashSet<&str>,
) -> Option<LayoutNode> {
    let mut out = herdr_app_node_to_layout_inner(node, available)?;
    recompute_layout_rects(&mut out, [0.0, 0.0, 1.0, 1.0]);
    Some(out)
}

fn herdr_app_node_to_layout_inner(
    node: &HerdrAppNode,
    available: &HashSet<&str>,
) -> Option<LayoutNode> {
    if let Some(addr) = node.terminal_addr() {
        return available.contains(addr).then(|| leaf_node(addr));
    }
    let children = node.children.as_ref()?;
    let mut converted: Vec<(LayoutNode, f64)> = Vec::new();
    for ch in children {
        if let Some(n) = herdr_app_node_to_layout_inner(ch, available) {
            converted.push((n, ch.size_weight()));
        }
    }
    if converted.is_empty() {
        return None;
    }
    if converted.len() == 1 {
        return Some(converted.remove(0).0);
    }
    let direction = if node.node_type.eq_ignore_ascii_case("column") {
        "vertical"
    } else {
        "horizontal"
    };
    fold_weighted_splits(&converted, direction)
}

fn fold_weighted_splits(items: &[(LayoutNode, f64)], direction: &str) -> Option<LayoutNode> {
    match items {
        [] => None,
        [(only, _)] => Some(only.clone()),
        [(first, w0), rest @ ..] => {
            let tail = fold_weighted_splits(rest, direction)?;
            let rest_w: f64 = rest.iter().map(|(_, w)| *w).sum();
            let total = (*w0 + rest_w).max(0.001);
            let ratio = (*w0 / total).clamp(0.1, 0.9);
            Some(LayoutNode {
                rect: vec![0.0, 0.0, 1.0, 1.0],
                split_id: Some(format!("ha-sp-{}", &Uuid::new_v4().simple().to_string()[..8])),
                block_id: None,
                split: Some(LayoutSplit {
                    direction: direction.to_string(),
                    ratio,
                    before: Box::new(first.clone()),
                    after: Box::new(tail),
                }),
            })
        }
    }
}

/// Convert a Retty `LayoutNode` back to official `herdr-app`'s `Tab::root` container `Node`.
pub fn layout_to_herdr_app_root(
    tab_id: &str,
    layout: &LayoutNode,
    prev_root: Option<&HerdrAppNode>,
) -> HerdrAppNode {
    let mut existing_pane_ids = HashMap::new();
    if let Some(prev) = prev_root {
        prev.collect_pane_ids(&mut existing_pane_ids);
    }
    if let Some(split) = &layout.split {
        let mut node = layout_split_to_herdr_app_node(split, tab_id, &existing_pane_ids);
        if let Some(prev) = prev_root {
            if prev.floating.is_some() {
                node.floating = prev.floating.clone();
            }
        }
        node
    } else if let Some(addr) = layout.block_id.as_deref().filter(|s| !s.is_empty()) {
        let pane_id = existing_pane_ids
            .get(addr)
            .cloned()
            .unwrap_or_else(|| fresh_herdr_app_id("p"));
        HerdrAppNode {
            id: tab_id.to_string(),
            node_type: "row".to_string(),
            content: None,
            children: Some(vec![HerdrAppNode {
                id: pane_id,
                node_type: "block".to_string(),
                content: Some(json!({ "terminal": addr })),
                children: None,
                size: None,
                floating: None,
                rest: Map::new(),
            }]),
            size: None,
            floating: prev_root.and_then(|p| p.floating.clone()),
            rest: Map::new(),
        }
    } else {
        HerdrAppNode {
            id: tab_id.to_string(),
            node_type: "row".to_string(),
            content: None,
            children: Some(Vec::new()),
            size: None,
            floating: None,
            rest: Map::new(),
        }
    }
}

fn layout_split_to_herdr_app_node(
    split: &LayoutSplit,
    container_id: &str,
    existing_pane_ids: &HashMap<String, String>,
) -> HerdrAppNode {
    let node_type = if split.direction == "vertical" {
        "column"
    } else {
        "row"
    };
    let r = split.ratio.clamp(0.1, 0.9);
    let mut first = layout_node_to_herdr_app_child(&split.before, existing_pane_ids);
    let mut second = layout_node_to_herdr_app_child(&split.after, existing_pane_ids);
    if (r - 0.5).abs() > 0.005 {
        first.size = Some(json!({ "weight": (r * 1000.0).round() / 1000.0 }));
        second.size = Some(json!({ "weight": ((1.0 - r) * 1000.0).round() / 1000.0 }));
    }
    HerdrAppNode {
        id: container_id.to_string(),
        node_type: node_type.to_string(),
        content: None,
        children: Some(vec![first, second]),
        size: None,
        floating: None,
        rest: Map::new(),
    }
}

fn layout_node_to_herdr_app_child(
    node: &LayoutNode,
    existing_pane_ids: &HashMap<String, String>,
) -> HerdrAppNode {
    if let Some(split) = &node.split {
        let cid = node
            .split_id
            .clone()
            .unwrap_or_else(|| fresh_herdr_app_id("n"));
        layout_split_to_herdr_app_node(split, &cid, existing_pane_ids)
    } else {
        let addr = node.block_id.as_deref().unwrap_or("");
        let pane_id = existing_pane_ids
            .get(addr)
            .cloned()
            .unwrap_or_else(|| fresh_herdr_app_id("p"));
        HerdrAppNode {
            id: pane_id,
            node_type: "block".to_string(),
            content: Some(json!({ "terminal": addr })),
            children: None,
            size: None,
            floating: None,
            rest: Map::new(),
        }
    }
}

// ============================================================================
// Name / path helpers
// ============================================================================

fn path_basename(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_end_matches(['/', '\\']);
    if trimmed.is_empty() {
        return None;
    }
    let name = trimmed.rsplit(['/', '\\']).next().unwrap_or(trimmed).trim();
    (!name.is_empty()).then(|| name.to_string())
}

/// Derive a space's display name when `herdr-app`'s `space.name` is empty, matching
/// official `herdr-app`'s `Model::space_name` behavior (first terminal cwd basename ->
/// space folder basename -> terminal `where` label prefix -> `"Default"`).
pub fn derive_herdr_space_name(
    space_name: &str,
    space_folder: &str,
    first_terminal: Option<&HcTerminal>,
) -> String {
    let trimmed = space_name.trim();
    if !trimmed.is_empty() {
        return trimmed.to_string();
    }
    if let Some(term) = first_terminal {
        if let Some(cwd) = term.effective_cwd() {
            if let Some(base) = path_basename(cwd) {
                return base;
            }
        }
        if let Some(where_lbl) = term.labels.get("where") {
            let prefix = where_lbl.split(" / ").next().unwrap_or("").trim();
            if !prefix.is_empty() {
                return prefix.to_string();
            }
        }
    }
    if let Some(base) = path_basename(space_folder) {
        return base;
    }
    "Default".to_string()
}

/// Format official `herdr-app`'s `where` terminal label: `"<space> / <tab>"`.
pub fn format_herdr_where_label(
    session_label: &str,
    tab_label: Option<&str>,
    tab_index_zero_based: usize,
) -> String {
    let space = session_label.trim();
    let tab = tab_label
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .unwrap_or_else(|| format!("tab {}", tab_index_zero_based + 1));
    if space.is_empty() {
        tab
    } else {
        format!("{space} / {tab}")
    }
}

// ============================================================================
// Multi-doc merge: `sheprd.spaces` + `herdr-app` + `herdr.space` labels + `retty-layout`
// ============================================================================

/// Merge `sheprd.spaces`, `herdr-app`, `herdr.space` terminal labels, and Retty's local/legacy
/// layout into a unified `HerdrHostLayout`, preserving each session's originating protocol
/// (`Sheprd`, `HerdrApp`, or `RettyFallback`) and all live focus/zoom/floating/owner state.
pub fn merge_herdr_docs(
    sheprd_doc: Option<&SheprdSpacesDoc>,
    herdr_app_doc: Option<&HerdrAppDoc>,
    prev_layout: &HerdrHostLayout,
    live_terminals: &[HcTerminal],
) -> HerdrHostLayout {
    let local_live: Vec<&HcTerminal> = live_terminals
        .iter()
        .filter(|t| !t.is_federated_remote())
        .collect();
    let live_set: HashSet<&str> = local_live.iter().map(|t| t.address.as_str()).collect();
    let term_by_addr: HashMap<&str, &HcTerminal> = local_live
        .iter()
        .map(|t| (t.address.as_str(), *t))
        .collect();

    // Snapshot previous UI state (active tab, focused/zoomed pane, floating layers) so remote
    // doc refreshes never clobber local Retty view state.
    let prev_active_win: HashMap<&str, Option<&str>> = prev_layout
        .sessions
        .iter()
        .map(|s| (s.session_id.as_str(), s.active_window_id.as_deref()))
        .collect();
    let mut prev_win_state: HashMap<&str, (&HerdrWindow, Vec<HerdrFloatingLayer>)> = HashMap::new();
    for s in &prev_layout.sessions {
        for w in &s.windows {
            let live_floats: Vec<HerdrFloatingLayer> = w
                .floating
                .iter()
                .filter_map(|fl| {
                    let pruned = prune_layout_with_set(&fl.layout, &live_set)?;
                    Some(HerdrFloatingLayer {
                        layer_id: fl.layer_id.clone(),
                        bounds: fl.bounds,
                        layout: pruned,
                    })
                })
                .collect();
            prev_win_state.insert(w.window_id.as_str(), (w, live_floats));
        }
    }

    let mut unclaimed: HashSet<&str> = live_set.clone();
    let mut sessions: Vec<HerdrSession> = Vec::new();

    // Helper to claim floating blocks attached to a preserved window
    let take_preserved_window_state =
        |wid: &str,
         layout: &LayoutNode,
         unclaimed: &mut HashSet<&str>|
         -> (Option<String>, Option<String>, Vec<HerdrFloatingLayer>) {
            let mut floating = Vec::new();
            let mut focused = None;
            let mut zoomed = None;
            if let Some((pw, fls)) = prev_win_state.get(wid) {
                for fl in fls {
                    let mut keep_ids = HashSet::new();
                    for (bid, _) in fl.layout.leaves() {
                        if unclaimed.contains(bid.as_str()) {
                            keep_ids.insert(bid);
                        }
                    }
                    let keep_refs: HashSet<&str> = keep_ids.iter().map(String::as_str).collect();
                    if let Some(pruned) = prune_layout_with_set(&fl.layout, &keep_refs) {
                        for (bid, _) in pruned.leaves() {
                            unclaimed.remove(bid.as_str());
                        }
                        floating.push(HerdrFloatingLayer {
                            layer_id: fl.layer_id.clone(),
                            bounds: fl.bounds,
                            layout: pruned,
                        });
                    }
                }
                focused = pw.focused_block_id.clone();
                zoomed = pw.zoomed_block_id.clone();
            }
            let mut all_leaves: Vec<String> = layout.leaves().into_iter().map(|(id, _)| id).collect();
            for fl in &floating {
                all_leaves.extend(fl.layout.leaves().into_iter().map(|(id, _)| id));
            }
            if focused
                .as_deref()
                .is_none_or(|f| !all_leaves.iter().any(|l| l == f))
            {
                focused = all_leaves.first().cloned();
            }
            if zoomed
                .as_deref()
                .is_some_and(|z| !layout.leaves().iter().any(|(l, _)| l == z))
            {
                zoomed = None;
            }
            (focused, zoomed, floating)
        };

    // 1. `sheprd.spaces` — Sheprd-created workspaces & splits
    if let Some(doc) = sheprd_doc {
        let mut tabs_by_ws: HashMap<&str, Vec<&SheprdTab>> = HashMap::new();
        for tab in &doc.tabs {
            tabs_by_ws
                .entry(tab.workspace_id.as_str())
                .or_default()
                .push(tab);
        }

        let mut seen_ws_ids: HashSet<&str> = HashSet::new();
        for ws in &doc.workspaces {
            seen_ws_ids.insert(ws.id.as_str());
            let Some(ws_tabs) = tabs_by_ws.get(ws.id.as_str()) else {
                continue;
            };
            let mut windows = Vec::new();
            for tab in ws_tabs {
                let Some(layout) = sheprd_pane_to_layout(&tab.panes, &unclaimed) else {
                    continue;
                };
                for (bid, _) in layout.leaves() {
                    unclaimed.remove(bid.as_str());
                }
                let wid = if tab.id.is_empty() {
                    fresh_sheprd_id("tab")
                } else {
                    tab.id.clone()
                };
                let (focused, zoomed, floating) =
                    take_preserved_window_state(&wid, &layout, &mut unclaimed);
                let title_trim = tab.title.trim();
                let label = (!title_trim.is_empty() && title_trim != "Terminal")
                    .then(|| title_trim.to_string());
                windows.push(HerdrWindow {
                    window_id: wid,
                    label,
                    focused_block_id: focused,
                    zoomed_block_id: zoomed,
                    layout,
                    floating,
                });
            }
            if !windows.is_empty() {
                let first_term = windows
                    .first()
                    .and_then(|w| w.layout.leaves().into_iter().next())
                    .and_then(|(bid, _)| term_by_addr.get(bid.as_str()).copied());
                let label = if !ws.label.trim().is_empty() {
                    ws.label.trim().to_string()
                } else {
                    derive_herdr_space_name("", &ws.cwd, first_term)
                };
                let active_window_id = prev_active_win
                    .get(ws.id.as_str())
                    .and_then(|aw| *aw)
                    .filter(|aw| windows.iter().any(|w| w.window_id == *aw))
                    .map(String::from)
                    .or_else(|| windows.first().map(|w| w.window_id.clone()));
                sessions.push(HerdrSession {
                    session_id: ws.id.clone(),
                    label,
                    active_window_id,
                    windows,
                    origin: HerdrSessionOrigin::Sheprd,
                    explicit_name: true,
                    folder: (!ws.cwd.trim().is_empty()).then(|| ws.cwd.clone()),
                    custom_label: ws.custom,
                });
            }
        }

        // Also rescue any orphan tabs in `sheprd.spaces` whose workspace_id wasn't in `workspaces[]`
        for (ws_id, ws_tabs) in &tabs_by_ws {
            if seen_ws_ids.contains(ws_id) {
                continue;
            }
            let mut windows = Vec::new();
            for tab in ws_tabs {
                let Some(layout) = sheprd_pane_to_layout(&tab.panes, &unclaimed) else {
                    continue;
                };
                for (bid, _) in layout.leaves() {
                    unclaimed.remove(bid.as_str());
                }
                let wid = if tab.id.is_empty() {
                    fresh_sheprd_id("tab")
                } else {
                    tab.id.clone()
                };
                let (focused, zoomed, floating) =
                    take_preserved_window_state(&wid, &layout, &mut unclaimed);
                let title_trim = tab.title.trim();
                let label = (!title_trim.is_empty() && title_trim != "Terminal")
                    .then(|| title_trim.to_string());
                windows.push(HerdrWindow {
                    window_id: wid,
                    label,
                    focused_block_id: focused,
                    zoomed_block_id: zoomed,
                    layout,
                    floating,
                });
            }
            if !windows.is_empty() {
                let first_term = windows
                    .first()
                    .and_then(|w| w.layout.leaves().into_iter().next())
                    .and_then(|(bid, _)| term_by_addr.get(bid.as_str()).copied());
                let label = derive_herdr_space_name("", "", first_term);
                let sid = if ws_id.is_empty() {
                    fresh_sheprd_id("space")
                } else {
                    (*ws_id).to_string()
                };
                let active_window_id = windows.first().map(|w| w.window_id.clone());
                sessions.push(HerdrSession {
                    session_id: sid,
                    label,
                    active_window_id,
                    windows,
                    origin: HerdrSessionOrigin::Sheprd,
                    explicit_name: false,
                    folder: first_term
                        .and_then(|t| t.effective_cwd())
                        .map(String::from),
                    custom_label: false,
                });
            }
        }
    }

    // 2. Official `herdr-app` spaces & splits
    if let Some(doc) = herdr_app_doc {
        for space in &doc.spaces {
            let mut windows = Vec::new();
            for tab in &space.tabs {
                let Some(layout) = herdr_app_node_to_layout(&tab.root, &unclaimed) else {
                    continue;
                };
                for (bid, _) in layout.leaves() {
                    unclaimed.remove(bid.as_str());
                }
                let wid = if tab.id.is_empty() {
                    fresh_herdr_app_id("tb")
                } else {
                    tab.id.clone()
                };
                let (focused, zoomed, floating) =
                    take_preserved_window_state(&wid, &layout, &mut unclaimed);
                let label = (!tab.name.trim().is_empty()).then(|| tab.name.trim().to_string());
                windows.push(HerdrWindow {
                    window_id: wid,
                    label,
                    focused_block_id: focused,
                    zoomed_block_id: zoomed,
                    layout,
                    floating,
                });
            }
            if !windows.is_empty() {
                let first_term = windows
                    .first()
                    .and_then(|w| w.layout.leaves().into_iter().next())
                    .and_then(|(bid, _)| term_by_addr.get(bid.as_str()).copied());
                let explicit_name = !space.name.trim().is_empty();
                let label = derive_herdr_space_name(&space.name, &space.folder, first_term);
                let sid = if space.id.is_empty() {
                    fresh_herdr_app_id("sp")
                } else {
                    space.id.clone()
                };
                let active_window_id = prev_active_win
                    .get(sid.as_str())
                    .and_then(|aw| *aw)
                    .filter(|aw| windows.iter().any(|w| w.window_id == *aw))
                    .map(String::from)
                    .or_else(|| windows.first().map(|w| w.window_id.clone()));
                sessions.push(HerdrSession {
                    session_id: sid,
                    label,
                    active_window_id,
                    windows,
                    origin: HerdrSessionOrigin::HerdrApp,
                    explicit_name,
                    folder: (!space.folder.trim().is_empty()).then(|| space.folder.clone()),
                    custom_label: explicit_name,
                });
            }
        }
    }

    // 3. Official `herdr.space` (+ optional `herdr.tab`) label adoption on unclaimed live terminals
    for &term in &local_live {
        if !unclaimed.contains(term.address.as_str()) {
            continue;
        }
        let Some(space_id) = term
            .labels
            .get("herdr.space")
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        unclaimed.remove(term.address.as_str());
        let tab_id = term
            .labels
            .get("herdr.tab")
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .map(String::from)
            .unwrap_or_else(|| fresh_herdr_app_id("tb"));
        let win = HerdrWindow {
            window_id: tab_id.clone(),
            label: None,
            focused_block_id: Some(term.address.clone()),
            zoomed_block_id: None,
            layout: leaf_node(&term.address),
            floating: Vec::new(),
        };
        if let Some(existing) = sessions.iter_mut().find(|s| s.session_id == space_id) {
            existing.windows.push(win);
            if existing.active_window_id.is_none() {
                existing.active_window_id = Some(tab_id);
            }
        } else {
            let label = derive_herdr_space_name("", "", Some(term));
            sessions.push(HerdrSession {
                session_id: space_id.to_string(),
                label,
                active_window_id: Some(tab_id),
                windows: vec![win],
                origin: HerdrSessionOrigin::HerdrApp,
                explicit_name: false,
                folder: term.effective_cwd().map(String::from),
                custom_label: false,
            });
        }
    }

    // 4. Preserve remaining Retty/legacy sessions (e.g. `Session 2` from `retty-layout` or custom
    //    sessions created before `herdr-app` sync existed) whose terminals are still live & unclaimed.
    //    Keep named sessions ahead of `"hc-default"` so the catch-all Default stays cleanly at the end.
    let existing_session_ids: HashSet<String> =
        sessions.iter().map(|s| s.session_id.clone()).collect();
    let ordered_prev = prev_layout
        .sessions
        .iter()
        .filter(|s| s.session_id != "hc-default")
        .chain(
            prev_layout
                .sessions
                .iter()
                .filter(|s| s.session_id == "hc-default"),
        );
    for prev_sess in ordered_prev {
        if existing_session_ids.contains(&prev_sess.session_id) {
            continue;
        }
        let mut kept_windows = Vec::new();
        for pw in &prev_sess.windows {
            let tiled = prune_layout_with_set(&pw.layout, &unclaimed);
            if let Some(ref tl) = tiled {
                for (bid, _) in tl.leaves() {
                    unclaimed.remove(bid.as_str());
                }
            }
            let mut kept_fl = Vec::new();
            for fl in &pw.floating {
                if let Some(pruned) = prune_layout_with_set(&fl.layout, &unclaimed) {
                    for (bid, _) in pruned.leaves() {
                        unclaimed.remove(bid.as_str());
                    }
                    kept_fl.push(HerdrFloatingLayer {
                        layer_id: fl.layer_id.clone(),
                        bounds: fl.bounds,
                        layout: pruned,
                    });
                }
            }
            if tiled.is_none() && kept_fl.is_empty() {
                continue;
            }
            let layout = tiled.unwrap_or_else(|| LayoutNode {
                rect: vec![0.0, 0.0, 1.0, 1.0],
                split_id: None,
                block_id: None,
                split: None,
            });
            let mut leaves: Vec<String> = layout.leaves().into_iter().map(|(id, _)| id).collect();
            for fl in &kept_fl {
                leaves.extend(fl.layout.leaves().into_iter().map(|(id, _)| id));
            }
            let focused = pw
                .focused_block_id
                .clone()
                .filter(|f| leaves.iter().any(|l| l == f))
                .or_else(|| leaves.first().cloned());
            let zoomed = pw
                .zoomed_block_id
                .clone()
                .filter(|z| layout.leaves().iter().any(|(l, _)| l == z));
            kept_windows.push(HerdrWindow {
                window_id: pw.window_id.clone(),
                label: pw.label.clone(),
                focused_block_id: focused,
                zoomed_block_id: zoomed,
                layout,
                floating: kept_fl,
            });
        }
        if !kept_windows.is_empty() {
            let active_window_id = prev_sess
                .active_window_id
                .clone()
                .filter(|aw| kept_windows.iter().any(|w| w.window_id == *aw))
                .or_else(|| kept_windows.first().map(|w| w.window_id.clone()));
            sessions.push(HerdrSession {
                session_id: prev_sess.session_id.clone(),
                label: prev_sess.label.clone(),
                active_window_id,
                windows: kept_windows,
                origin: prev_sess.origin,
                explicit_name: prev_sess.explicit_name,
                folder: prev_sess.folder.clone(),
                custom_label: prev_sess.custom_label,
            });
        }
    }

    // 5. Fallback `"Default"` (`hc-default`) for any remaining truly unmapped live terminals
    //    (e.g. `hc run` from CLI) so nothing live is ever invisible in Retty.
    let mut leftover: Vec<&HcTerminal> = local_live
        .iter()
        .copied()
        .filter(|t| unclaimed.contains(t.address.as_str()))
        .collect();
    if !leftover.is_empty() {
        let def_idx = if let Some(idx) = sessions.iter().position(|s| s.session_id == "hc-default")
        {
            idx
        } else {
            sessions.push(HerdrSession {
                session_id: "hc-default".to_string(),
                label: "Default".to_string(),
                active_window_id: None,
                windows: Vec::new(),
                origin: HerdrSessionOrigin::RettyFallback,
                explicit_name: true,
                folder: None,
                custom_label: false,
            });
            sessions.len() - 1
        };
        let sess = &mut sessions[def_idx];
        for term in leftover.drain(..) {
            let wid = format!("hc-w-{}", &Uuid::new_v4().simple().to_string()[..8]);
            sess.windows.push(HerdrWindow {
                window_id: wid.clone(),
                label: None,
                focused_block_id: Some(term.address.clone()),
                zoomed_block_id: None,
                layout: leaf_node(&term.address),
                floating: Vec::new(),
            });
            if sess.active_window_id.is_none() {
                sess.active_window_id = Some(wid);
            }
        }
    }

    let mut block_labels = prev_layout.block_labels.clone();
    block_labels.retain(|bid, _| live_set.contains(bid.as_str()));
    let mut block_owners = prev_layout.block_owners.clone();
    block_owners.retain(|bid, _| live_set.contains(bid.as_str()));

    HerdrHostLayout {
        sessions,
        block_labels,
        block_owners,
    }
}

fn prune_layout_with_set(node: &LayoutNode, allowed: &HashSet<&str>) -> Option<LayoutNode> {
    if let Some(split) = &node.split {
        let before = prune_layout_with_set(&split.before, allowed);
        let after = prune_layout_with_set(&split.after, allowed);
        match (before, after) {
            (Some(b), Some(a)) => Some(LayoutNode {
                rect: node.rect.clone(),
                split_id: node.split_id.clone(),
                block_id: None,
                split: Some(LayoutSplit {
                    direction: split.direction.clone(),
                    ratio: split.ratio,
                    before: Box::new(b),
                    after: Box::new(a),
                }),
            }),
            (Some(only), None) | (None, Some(only)) => Some(only),
            (None, None) => None,
        }
    } else if let Some(bid) = &node.block_id {
        allowed.contains(bid.as_str()).then(|| node.clone())
    } else {
        None
    }
}

// ============================================================================
// Targeted doc patchers (write-back without clobbering unrelated entries)
// ============================================================================

/// Patch ONLY `HerdrSessionOrigin::HerdrApp` sessions from `layout` into `base` `"herdr-app"` doc,
/// preserving unknown fields (`rest`), existing pane IDs, and any non-terminal spaces not removed.
pub fn apply_layout_to_herdr_app_doc(
    base: Option<&HerdrAppDoc>,
    layout: &HerdrHostLayout,
    live_terms: &HashMap<String, HcTerminal>,
    removed_session_ids: &HashSet<String>,
) -> HerdrAppDoc {
    let prev_doc = base.cloned().unwrap_or_default();
    let prev_spaces_by_id: HashMap<String, HerdrAppSpace> = prev_doc
        .spaces
        .iter()
        .map(|s| (s.id.clone(), s.clone()))
        .collect();

    let ha_sessions: Vec<&HerdrSession> = layout
        .sessions
        .iter()
        .filter(|s| s.origin == HerdrSessionOrigin::HerdrApp)
        .collect();
    let ha_ids: HashSet<&str> = ha_sessions.iter().map(|s| s.session_id.as_str()).collect();

    let mut out_spaces: Vec<HerdrAppSpace> = Vec::new();

    // Preserve any existing space in `herdr-app` that has non-terminal/mod blocks or federated
    // remote-machine terminals (e.g. `gvpve/t1y`) and wasn't explicitly removed.
    for prev_sp in &prev_doc.spaces {
        if ha_ids.contains(prev_sp.id.as_str()) || removed_session_ids.contains(&prev_sp.id) {
            continue;
        }
        let preserve = prev_sp.tabs.iter().any(|t| {
            t.root.has_non_terminal_blocks() || t.root.has_federated_remote_terminals()
        });
        if preserve {
            out_spaces.push(prev_sp.clone());
        }
    }

    for sess in ha_sessions {
        let prev_sp = prev_spaces_by_id.get(&sess.session_id);
        let prev_tabs_by_id: HashMap<&str, &HerdrAppTab> = prev_sp
            .map(|sp| sp.tabs.iter().map(|t| (t.id.as_str(), t)).collect())
            .unwrap_or_default();

        let mut tabs: Vec<HerdrAppTab> = Vec::new();
        for win in &sess.windows {
            if win.layout.leaves().is_empty() {
                continue;
            }
            let prev_tab = prev_tabs_by_id.get(win.window_id.as_str()).copied();
            let root = layout_to_herdr_app_root(
                &win.window_id,
                &win.layout,
                prev_tab.map(|t| &t.root),
            );
            tabs.push(HerdrAppTab {
                id: win.window_id.clone(),
                name: win.label.clone().unwrap_or_default(),
                root,
                rest: prev_tab.map(|t| t.rest.clone()).unwrap_or_default(),
            });
        }
        if tabs.is_empty() {
            continue;
        }
        let folder = sess
            .folder
            .clone()
            .or_else(|| {
                prev_sp
                    .map(|sp| sp.folder.clone())
                    .filter(|s| !s.is_empty())
            })
            .or_else(|| {
                sess.windows
                    .first()
                    .and_then(|w| w.layout.leaves().into_iter().next())
                    .and_then(|(bid, _)| live_terms.get(&bid))
                    .and_then(|t| t.effective_cwd())
                    .map(String::from)
            })
            .unwrap_or_default();
        let name = if sess.explicit_name {
            sess.label.clone()
        } else {
            String::new()
        };
        out_spaces.push(HerdrAppSpace {
            id: sess.session_id.clone(),
            name,
            folder,
            tabs,
            rest: prev_sp.map(|sp| sp.rest.clone()).unwrap_or_default(),
        });
    }

    HerdrAppDoc {
        spaces: out_spaces,
        rest: prev_doc.rest,
    }
}

/// Patch ONLY `HerdrSessionOrigin::Sheprd` sessions from `layout` into `base` `"sheprd.spaces"` doc,
/// preserving untouched workspaces (e.g. empty workspaces Sheprd keeps open) and all unknown fields.
pub fn apply_layout_to_sheprd_doc(
    base: Option<&SheprdSpacesDoc>,
    layout: &HerdrHostLayout,
    live_terms: &HashMap<String, HcTerminal>,
    removed_session_ids: &HashSet<String>,
) -> SheprdSpacesDoc {
    let prev_doc = base.cloned().unwrap_or_default();
    let sheprd_sessions: Vec<&HerdrSession> = layout
        .sessions
        .iter()
        .filter(|s| s.origin == HerdrSessionOrigin::Sheprd)
        .collect();
    let active_by_id: HashMap<&str, &HerdrSession> = sheprd_sessions
        .iter()
        .map(|s| (s.session_id.as_str(), *s))
        .collect();

    let prev_tabs_by_id: HashMap<&str, &SheprdTab> = prev_doc
        .tabs
        .iter()
        .map(|t| (t.id.as_str(), t))
        .collect();

    // 1. Update workspaces in-place, drop only explicitly removed ones, preserve empty/untouched ones
    let mut out_workspaces: Vec<SheprdWorkspace> = Vec::new();
    let mut emitted_ws_ids: HashSet<String> = HashSet::new();
    for prev_ws in &prev_doc.workspaces {
        if removed_session_ids.contains(&prev_ws.id) {
            continue;
        }
        if let Some(sess) = active_by_id.get(prev_ws.id.as_str()) {
            let cwd = sess
                .folder
                .clone()
                .filter(|s| !s.is_empty())
                .or_else(|| (!prev_ws.cwd.is_empty()).then(|| prev_ws.cwd.clone()))
                .or_else(|| {
                    sess.windows
                        .first()
                        .and_then(|w| w.layout.leaves().into_iter().next())
                        .and_then(|(bid, _)| live_terms.get(&bid))
                        .and_then(|t| t.effective_cwd())
                        .map(String::from)
                })
                .unwrap_or_default();
            out_workspaces.push(SheprdWorkspace {
                id: prev_ws.id.clone(),
                label: sess.label.clone(),
                cwd,
                custom: sess.custom_label || prev_ws.custom,
                rest: prev_ws.rest.clone(),
            });
            emitted_ws_ids.insert(prev_ws.id.clone());
        } else {
            // Untouched workspace (e.g. an empty workspace in Sheprd): keep it intact!
            out_workspaces.push(prev_ws.clone());
            emitted_ws_ids.insert(prev_ws.id.clone());
        }
    }
    for sess in &sheprd_sessions {
        if emitted_ws_ids.contains(&sess.session_id) {
            continue;
        }
        let cwd = sess
            .folder
            .clone()
            .or_else(|| {
                sess.windows
                    .first()
                    .and_then(|w| w.layout.leaves().into_iter().next())
                    .and_then(|(bid, _)| live_terms.get(&bid))
                    .and_then(|t| t.effective_cwd())
                    .map(String::from)
            })
            .unwrap_or_default();
        out_workspaces.push(SheprdWorkspace {
            id: sess.session_id.clone(),
            label: sess.label.clone(),
            cwd,
            custom: sess.custom_label,
            rest: Map::new(),
        });
        emitted_ws_ids.insert(sess.session_id.clone());
    }

    // 2. Rebuild tabs: keep tabs for untouched workspaces, replace tabs for active/removed workspaces
    let mut out_tabs: Vec<SheprdTab> = Vec::new();
    for prev_tab in &prev_doc.tabs {
        if removed_session_ids.contains(&prev_tab.workspace_id)
            || active_by_id.contains_key(prev_tab.workspace_id.as_str())
        {
            continue;
        }
        out_tabs.push(prev_tab.clone());
    }
    for sess in &sheprd_sessions {
        for win in &sess.windows {
            let Some(panes) = layout_to_sheprd_pane(&win.layout) else {
                continue;
            };
            let prev_tab = prev_tabs_by_id.get(win.window_id.as_str()).copied();
            let title = win
                .label
                .clone()
                .or_else(|| prev_tab.map(|t| t.title.clone()).filter(|s| !s.is_empty()))
                .unwrap_or_else(|| "Terminal".to_string());
            out_tabs.push(SheprdTab {
                id: win.window_id.clone(),
                workspace_id: sess.session_id.clone(),
                title,
                panes,
                rest: prev_tab.map(|t| t.rest.clone()).unwrap_or_default(),
            });
        }
    }

    SheprdSpacesDoc {
        format: if prev_doc.format == 0 {
            1
        } else {
            prev_doc.format
        },
        workspaces: out_workspaces,
        tabs: out_tabs,
        rest: prev_doc.rest,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::herdr::protocol::HcForeground;

    fn mk_term(addr: &str, cwd: &str, labels: &[(&str, &str)]) -> HcTerminal {
        let mut lbl = HashMap::new();
        for (k, v) in labels {
            lbl.insert((*k).to_string(), (*v).to_string());
        }
        HcTerminal {
            address: addr.to_string(),
            cwd: cwd.to_string(),
            state: "live".to_string(),
            foreground: Some(HcForeground {
                pid: 1,
                name: "bash".to_string(),
                argv: vec!["bash".to_string()],
                cwd: cwd.to_string(),
            }),
            labels: lbl,
            ..Default::default()
        }
    }

    #[test]
    fn merges_real_gv_sheprd_herdr_app_legacy_and_unmapped_terminals() {
        let sheprd_json = json!({
            "format": 1,
            "workspaces": [
                {"id": "space-empty", "label": "FLL_with_bg_apps", "cwd": "/w/fll", "custom": true},
                {"id": "space-tech", "label": "techreview", "cwd": "/w/techreview", "custom": false},
                {"id": "space-bonito", "label": "bonito", "cwd": "/w/bonito", "custom": false, "extra_ws_field": 42}
            ],
            "tabs": [
                {"id": "tab-tech", "workspace_id": "space-tech", "title": "Terminal", "panes": "t10"},
                {"id": "tab-bonito", "workspace_id": "space-bonito", "title": "Terminal", "panes": {"axis": "column", "first": "t16", "second": "t17", "share": 600}}
            ]
        });
        let herdr_app_json = json!({
            "spaces": [
                {
                    "id": "sp55ba",
                    "name": "",
                    "folder": "",
                    "future_space_meta": "keep-me",
                    "tabs": [
                        {
                            "id": "tb41ee",
                            "name": "tab 2",
                            "root": {
                                "id": "tb41ee",
                                "type": "row",
                                "children": [
                                    {"id": "p908ce", "type": "block", "content": {"terminal": "t7"}}
                                ]
                            }
                        }
                    ]
                }
            ]
        });

        let sheprd_doc: SheprdSpacesDoc = serde_json::from_value(sheprd_json).unwrap();
        let herdr_app_doc: HerdrAppDoc = serde_json::from_value(herdr_app_json).unwrap();

        let mut legacy = HerdrHostLayout::default();
        legacy.reconcile(&[
            "t7".into(),
            "t10".into(),
            "t16".into(),
            "t17".into(),
            "t1f".into(),
        ]);
        let s2 = legacy.add_session(Some("Session 2".into()), "t1n".into());
        assert!(!s2.is_empty());
        // Simulate old Retty fallback origin for legacy session
        legacy.sessions[1].origin = HerdrSessionOrigin::RettyFallback;
        legacy.set_block_owner("t10", "Retty (Mac · macOS)".into());

        let live = vec![
            mk_term("t7", "/sources/memEater", &[("where", "memEater / tab 2")]),
            mk_term("t10", "/w/techreview", &[]),
            mk_term("t16", "/w/bonito", &[]),
            mk_term("t17", "/w/bonito", &[]),
            mk_term("t1n", "/w/perf", &[]),
            mk_term("t1f", "/home/zfu", &[]),
            mk_term("t20", "/w/labeled", &[("herdr.space", "sp-adopted"), ("herdr.tab", "tb-adopted")]),
        ];

        let merged = merge_herdr_docs(Some(&sheprd_doc), Some(&herdr_app_doc), &legacy, &live);

        // Expect: techreview (Sheprd), bonito (Sheprd w/ vertical split 0.6), memEater (HerdrApp),
        // sp-adopted (HerdrApp via herdr.space), Session 2 (RettyFallback), Default (t1f only)
        let labels: Vec<(&str, HerdrSessionOrigin)> = merged
            .sessions
            .iter()
            .map(|s| (s.label.as_str(), s.origin))
            .collect();
        assert_eq!(
            labels,
            vec![
                ("techreview", HerdrSessionOrigin::Sheprd),
                ("bonito", HerdrSessionOrigin::Sheprd),
                ("memEater", HerdrSessionOrigin::HerdrApp),
                ("labeled", HerdrSessionOrigin::HerdrApp),
                ("Session 2", HerdrSessionOrigin::RettyFallback),
                ("Default", HerdrSessionOrigin::RettyFallback),
            ]
        );

        // Verify bonito split reconstructed with vertical direction and 0.6 ratio
        let bonito = merged.sessions.iter().find(|s| s.label == "bonito").unwrap();
        assert_eq!(bonito.windows.len(), 1);
        let split = bonito.windows[0].layout.split.as_ref().unwrap();
        assert_eq!(split.direction, "vertical");
        assert!((split.ratio - 0.6).abs() < 1e-6);
        assert_eq!(split.before.block_id.as_deref(), Some("t16"));
        assert_eq!(split.after.block_id.as_deref(), Some("t17"));

        // Verify memEater kept explicit_name = false and tab 2 label
        let mem = merged.sessions.iter().find(|s| s.label == "memEater").unwrap();
        assert!(!mem.explicit_name);
        assert_eq!(mem.windows[0].label.as_deref(), Some("tab 2"));

        // Verify Default only holds truly unmapped t1f
        let def = merged.sessions.iter().find(|s| s.label == "Default").unwrap();
        assert_eq!(def.windows.len(), 1);
        assert_eq!(def.windows[0].layout.block_id.as_deref(), Some("t1f"));

        // Verify `to_rex_views()` tags ONLY Sheprd sessions and stays silent for `herdr-app` / fallback
        let (summaries, _) = merged.to_rex_views();
        let tags: Vec<(&str, Option<&str>)> = summaries
            .iter()
            .map(|s| (s.label.as_str(), s.sync_tag.as_deref()))
            .collect();
        assert_eq!(
            tags,
            vec![
                ("techreview", Some("sheprd")),
                ("bonito", Some("sheprd")),
                ("memEater", None),
                ("labeled", None),
                ("Session 2", None),
                ("Default", None),
            ]
        );

        // Verify block_owners survived
        assert_eq!(
            merged.block_owners.get("t10").map(String::as_str),
            Some("Retty (Mac · macOS)")
        );

        // Reconciling a newly spawned unmapped CLI terminal puts it into Default, NOT Sheprd's techreview!
        let mut reconciled = merged.clone();
        reconciled.reconcile(&[
            "t7".into(),
            "t10".into(),
            "t16".into(),
            "t17".into(),
            "t1n".into(),
            "t1f".into(),
            "t20".into(),
            "t99".into(),
        ]);
        let tech = reconciled.sessions.iter().find(|s| s.label == "techreview").unwrap();
        assert_eq!(tech.windows.len(), 1);
        let def2 = reconciled.sessions.iter().find(|s| s.session_id == "hc-default").unwrap();
        assert_eq!(def2.windows.len(), 2);
        assert!(def2.windows.iter().any(|w| w.layout.block_id.as_deref() == Some("t99")));
    }

    #[test]
    fn writes_sheprd_sessions_only_to_sheprd_doc_and_new_sessions_only_to_herdr_app_doc() {
        let sheprd_doc: SheprdSpacesDoc = serde_json::from_value(json!({
            "format": 1,
            "workspaces": [
                {"id": "space-empty", "label": "FLL_with_bg_apps", "cwd": "/w/fll", "custom": true},
                {"id": "space-bonito", "label": "bonito", "cwd": "/w/bonito", "custom": false, "keep_ws": true}
            ],
            "tabs": [
                {"id": "tab-bonito", "workspace_id": "space-bonito", "title": "Terminal", "panes": "t16", "keep_tab": "yes"}
            ]
        }))
        .unwrap();
        let herdr_app_doc: HerdrAppDoc = serde_json::from_value(json!({
            "spaces": [
                {
                    "id": "sp55ba",
                    "name": "",
                    "folder": "",
                    "keep_sp": 1,
                    "tabs": [
                        {
                            "id": "tb41ee",
                            "name": "tab 2",
                            "root": {
                                "id": "tb41ee",
                                "type": "row",
                                "children": [{"id": "p908ce", "type": "block", "content": {"terminal": "t7"}}]
                            }
                        }
                    ]
                }
            ]
        }))
        .unwrap();

        let live = vec![
            mk_term("t7", "/sources/memEater", &[]),
            mk_term("t16", "/w/bonito", &[]),
            mk_term("t17", "/w/bonito", &[]),
            mk_term("t30", "/w/newproj", &[]),
        ];
        let live_map: HashMap<String, HcTerminal> = live
            .iter()
            .map(|t| (t.address.clone(), t.clone()))
            .collect();

        let mut layout = merge_herdr_docs(
            Some(&sheprd_doc),
            Some(&herdr_app_doc),
            &HerdrHostLayout::default(),
            &live,
        );

        // 1. Edit Sheprd-created session `space-bonito`: split t16 vertically with t17 & resize to 0.35
        assert!(layout.split_block("space-bonito", "t16", "t17".into(), "vertical"));
        assert!(layout.resize_pane("space-bonito", "vertical", "t16", "t17", 0.35));
        assert!(layout.rename_session("space-bonito", "bonito-renamed"));

        // 2. Create brand-new session in Retty -> defaults to HerdrApp origin!
        let new_sid = layout.add_session(Some("My New Session".into()), "t30".into());
        assert_eq!(layout.session_origin(&new_sid), Some(HerdrSessionOrigin::HerdrApp));

        // 3. Patch `sheprd.spaces` -> includes bonito-renamed split + preserved empty workspace, NO HerdrApp sessions!
        let next_sheprd = apply_layout_to_sheprd_doc(
            Some(&sheprd_doc),
            &layout,
            &live_map,
            &HashSet::new(),
        );
        assert_eq!(next_sheprd.workspaces.len(), 2);
        assert_eq!(next_sheprd.workspaces[0].id, "space-empty");
        assert_eq!(next_sheprd.workspaces[1].id, "space-bonito");
        assert_eq!(next_sheprd.workspaces[1].label, "bonito-renamed");
        assert!(next_sheprd.workspaces[1].custom);
        assert_eq!(next_sheprd.workspaces[1].rest.get("keep_ws"), Some(&json!(true)));
        assert_eq!(next_sheprd.tabs.len(), 1);
        assert_eq!(next_sheprd.tabs[0].title, "Terminal");
        assert_eq!(next_sheprd.tabs[0].rest.get("keep_tab"), Some(&json!("yes")));
        match &next_sheprd.tabs[0].panes {
            SheprdPaneNode::Split { axis, first, second, share, .. } => {
                assert_eq!(axis, "column");
                assert_eq!(**first, SheprdPaneNode::Terminal("t16".into()));
                assert_eq!(**second, SheprdPaneNode::Terminal("t17".into()));
                assert_eq!(*share, 350);
            }
            other => panic!("expected split, got {other:?}"),
        }

        // 4. Patch `herdr-app` -> includes memEater (preserving name="" & pane ID p908ce & keep_sp) + My New Session, NO Sheprd sessions!
        let next_ha = apply_layout_to_herdr_app_doc(
            Some(&herdr_app_doc),
            &layout,
            &live_map,
            &HashSet::new(),
        );
        assert_eq!(next_ha.spaces.len(), 2);
        assert_eq!(next_ha.spaces[0].id, "sp55ba");
        assert_eq!(next_ha.spaces[0].name, ""); // preserved unnamed auto-name!
        assert_eq!(next_ha.spaces[0].rest.get("keep_sp"), Some(&json!(1)));
        assert_eq!(
            next_ha.spaces[0].tabs[0].root.children.as_ref().unwrap()[0].id,
            "p908ce"
        );
        assert_eq!(next_ha.spaces[1].id, new_sid);
        assert_eq!(next_ha.spaces[1].name, "My New Session");
        assert_eq!(next_ha.spaces[1].folder, "/w/newproj");
    }

    #[test]
    fn removing_sheprd_session_drops_only_that_workspace_and_keeps_others() {
        let sheprd_doc: SheprdSpacesDoc = serde_json::from_value(json!({
            "format": 1,
            "workspaces": [
                {"id": "space-empty", "label": "Empty", "cwd": "/w/empty", "custom": true},
                {"id": "space-a", "label": "A", "cwd": "/w/a", "custom": false},
                {"id": "space-b", "label": "B", "cwd": "/w/b", "custom": false}
            ],
            "tabs": [
                {"id": "tab-a", "workspace_id": "space-a", "title": "Terminal", "panes": "t1"},
                {"id": "tab-b", "workspace_id": "space-b", "title": "Terminal", "panes": "t2"}
            ]
        }))
        .unwrap();
        let live = vec![mk_term("t1", "/w/a", &[]), mk_term("t2", "/w/b", &[])];
        let live_map: HashMap<String, HcTerminal> = live
            .iter()
            .map(|t| (t.address.clone(), t.clone()))
            .collect();
        let mut layout = merge_herdr_docs(Some(&sheprd_doc), None, &HerdrHostLayout::default(), &live);
        layout.remove_session("space-a");

        let mut removed = HashSet::new();
        removed.insert("space-a".to_string());
        let next = apply_layout_to_sheprd_doc(Some(&sheprd_doc), &layout, &live_map, &removed);
        let ids: Vec<&str> = next.workspaces.iter().map(|w| w.id.as_str()).collect();
        assert_eq!(ids, vec!["space-empty", "space-b"]);
        assert_eq!(next.tabs.len(), 1);
        assert_eq!(next.tabs[0].workspace_id, "space-b");
    }

    #[test]
    fn excludes_federated_remote_terminals_from_host_layout_while_preserving_herdr_app_doc() {
        let local_t = mk_term("t1", "/Users/zfu/local", &[]);
        let remote_t = mk_term("gvpve/t1y", "/local/mnt/workspace/zfu", &[("where", "Session 1 / 1")]);
        assert!(local_t.is_local_live());
        assert!(remote_t.is_live());
        assert!(remote_t.is_federated_remote());
        assert!(!remote_t.is_local_live());

        // `herdr-app` doc on `mini` has a space referencing federated remote `gvpve/t1y`
        let ha_doc: HerdrAppDoc = serde_json::from_value(json!({
            "spaces": [
                {
                    "id": "sp-remote",
                    "name": "GV Remote",
                    "folder": "/local/mnt/workspace/zfu",
                    "tabs": [{
                        "id": "tb-remote",
                        "name": "",
                        "root": {
                            "type": "row",
                            "id": "tb-remote",
                            "children": [{
                                "type": "block",
                                "id": "p-remote",
                                "content": { "terminal": "gvpve/t1y" }
                            }]
                        }
                    }]
                }
            ]
        }))
        .unwrap();

        // Merging on `mini` must completely exclude `gvpve/t1y` from `mini`'s own sessions
        let live_mixed = vec![local_t.clone(), remote_t];
        let layout = merge_herdr_docs(None, Some(&ha_doc), &HerdrHostLayout::default(), &live_mixed);
        let all_blocks: Vec<String> = layout
            .sessions
            .iter()
            .flat_map(|s| s.windows.iter())
            .flat_map(|w| w.layout.leaves().into_iter().map(|(b, _)| b))
            .collect();
        assert_eq!(all_blocks, vec!["t1"]);

        // Writing `mini`'s local layout back to `herdr-app` must still preserve `Herdr.app`'s
        // remote-machine space `sp-remote` untouched.
        let mut live_map = HashMap::new();
        live_map.insert(local_t.address.clone(), local_t);
        let written = apply_layout_to_herdr_app_doc(
            Some(&ha_doc),
            &layout,
            &live_map,
            &HashSet::new(),
        );
        assert!(written.spaces.iter().any(|s| s.id == "sp-remote"));
    }
}
