use crate::rex::protocol::{
    BlockInfo, Layer, LayoutNode, LayoutSplit, SessionSummary, SessionView, WindowView,
    SHELL_FLAVOR, TERMINAL_CREATOR,
};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::PathBuf;
use uuid::Uuid;

/// Persistent client-side workspace layout for a `herdr-core` host.
/// `herdr-core` manages a flat pool of persistent terminals (`t1`, `t2`, ...); Retty maps them
/// into Rex-compatible `Session -> Window (Tab) -> Split Tree (LayoutNode)` structures so the
/// full 3-level workspace UI, drag/reorder, splits, and zoom work identically across both backends.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct HerdrHostLayout {
    pub sessions: Vec<HerdrSession>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HerdrSession {
    pub session_id: String,
    pub label: String,
    pub active_window_id: Option<String>,
    pub windows: Vec<HerdrWindow>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HerdrWindow {
    pub window_id: String,
    pub label: Option<String>,
    pub focused_block_id: Option<String>,
    pub zoomed_block_id: Option<String>,
    pub layout: LayoutNode,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct LayoutStoreFile {
    hosts: HashMap<String, HerdrHostLayout>,
}

impl HerdrHostLayout {
    fn store_path() -> PathBuf {
        let base = dirs::config_dir().unwrap_or_else(|| PathBuf::from("."));
        base.join("retty").join("herdr_layouts.json")
    }

    pub fn load_for_host(host_id: &str) -> Self {
        let path = Self::store_path();
        if let Ok(text) = fs::read_to_string(&path) {
            if let Ok(file) = serde_json::from_str::<LayoutStoreFile>(&text) {
                if let Some(layout) = file.hosts.get(host_id) {
                    return layout.clone();
                }
            }
        }
        Self::default()
    }

    pub fn save_for_host(&self, host_id: &str) {
        let path = Self::store_path();
        let mut file = fs::read_to_string(&path)
            .ok()
            .and_then(|s| serde_json::from_str::<LayoutStoreFile>(&s).ok())
            .unwrap_or_default();
        file.hosts.insert(host_id.to_string(), self.clone());
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if let Ok(json) = serde_json::to_string_pretty(&file) {
            let _ = fs::write(path, json);
        }
    }

    pub fn remove_host(host_id: &str) {
        let path = Self::store_path();
        if let Ok(text) = fs::read_to_string(&path) {
            if let Ok(mut file) = serde_json::from_str::<LayoutStoreFile>(&text) {
                if file.hosts.remove(host_id).is_some() {
                    if let Ok(json) = serde_json::to_string_pretty(&file) {
                        let _ = fs::write(path, json);
                    }
                }
            }
        }
    }

    /// Reconcile saved Sessions/Tabs/Splits with the current set of live `herdr-core` terminal addresses:
    /// - Prunes any terminal addresses no longer present (dropping empty windows, keeping at least 0 empty sessions if none exist).
    /// - Places any newly discovered live terminal into the default/first session as its own tab so CLI-created terminals appear immediately.
    pub fn reconcile(&mut self, live_addresses: &[String]) {
        let live_set: HashSet<&str> = live_addresses.iter().map(String::as_str).collect();

        // 1. Prune removed/finished terminals from existing windows
        for sess in &mut self.sessions {
            let mut kept_windows = Vec::new();
            for mut win in std::mem::take(&mut sess.windows) {
                if let Some(pruned) = prune_layout(&win.layout, &live_set) {
                    win.layout = pruned;
                    let leaves: Vec<String> = win.layout.leaves().into_iter().map(|(id, _)| id).collect();
                    if win
                        .focused_block_id
                        .as_deref()
                        .is_none_or(|f| !leaves.iter().any(|l| l == f))
                    {
                        win.focused_block_id = leaves.first().cloned();
                    }
                    if win
                        .zoomed_block_id
                        .as_deref()
                        .is_some_and(|z| !leaves.iter().any(|l| l == z))
                    {
                        win.zoomed_block_id = None;
                    }
                    kept_windows.push(win);
                }
            }
            sess.windows = kept_windows;
            if sess
                .active_window_id
                .as_deref()
                .is_none_or(|aw| !sess.windows.iter().any(|w| w.window_id == aw))
            {
                sess.active_window_id = sess.windows.first().map(|w| w.window_id.clone());
            }
        }
        self.sessions.retain(|s| !s.windows.is_empty());

        // 2. Collect already-mapped addresses
        let mut mapped: HashSet<String> = HashSet::new();
        for sess in &self.sessions {
            for win in &sess.windows {
                for (bid, _) in win.layout.leaves() {
                    mapped.insert(bid);
                }
            }
        }

        // 3. Add any unmapped live terminals to the first session (creating "Default" if needed)
        let unmapped: Vec<&String> = live_addresses
            .iter()
            .filter(|addr| !mapped.contains(addr.as_str()))
            .collect();
        if !unmapped.is_empty() {
            if self.sessions.is_empty() {
                self.sessions.push(HerdrSession {
                    session_id: "hc-default".to_string(),
                    label: "Default".to_string(),
                    active_window_id: None,
                    windows: Vec::new(),
                });
            }
            let sess = &mut self.sessions[0];
            for addr in unmapped {
                let wid = format!("hc-w-{}", short_id());
                sess.windows.push(HerdrWindow {
                    window_id: wid.clone(),
                    label: None,
                    focused_block_id: Some(addr.clone()),
                    zoomed_block_id: None,
                    layout: leaf_node(addr),
                });
                if sess.active_window_id.is_none() {
                    sess.active_window_id = Some(wid);
                }
            }
        }
    }

    /// Return the session_id owning `block_id`, if any.
    pub fn session_of_block(&self, block_id: &str) -> Option<String> {
        for sess in &self.sessions {
            for win in &sess.windows {
                if win.layout.leaves().iter().any(|(b, _)| b == block_id) {
                    return Some(sess.session_id.clone());
                }
            }
        }
        None
    }

    pub fn add_session(&mut self, label: Option<String>, terminal_addr: String) -> String {
        let sid = format!("hc-s-{}", short_id());
        let wid = format!("hc-w-{}", short_id());
        let lbl = label
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| format!("Session {}", self.sessions.len() + 1));
        self.sessions.push(HerdrSession {
            session_id: sid.clone(),
            label: lbl,
            active_window_id: Some(wid.clone()),
            windows: vec![HerdrWindow {
                window_id: wid,
                label: None,
                focused_block_id: Some(terminal_addr.clone()),
                zoomed_block_id: None,
                layout: leaf_node(&terminal_addr),
            }],
        });
        sid
    }

    pub fn add_window(&mut self, session_id: &str, terminal_addr: String) -> Option<String> {
        let idx = self
            .sessions
            .iter()
            .position(|s| s.session_id == session_id)
            .or_else(|| (!self.sessions.is_empty()).then_some(0))?;
        let sess = &mut self.sessions[idx];
        let wid = format!("hc-w-{}", short_id());
        sess.windows.push(HerdrWindow {
            window_id: wid.clone(),
            label: None,
            focused_block_id: Some(terminal_addr.clone()),
            zoomed_block_id: None,
            layout: leaf_node(&terminal_addr),
        });
        sess.active_window_id = Some(wid.clone());
        Some(wid)
    }

    pub fn split_block(
        &mut self,
        session_id: &str,
        anchor_block_id: &str,
        new_block_id: String,
        direction: &str,
    ) -> bool {
        let Some(sess) = self.sessions.iter_mut().find(|s| s.session_id == session_id) else {
            return false;
        };
        for win in &mut sess.windows {
            if insert_split(&mut win.layout, anchor_block_id, &new_block_id, direction, "after") {
                win.focused_block_id = Some(new_block_id);
                win.zoomed_block_id = None;
                return true;
            }
        }
        false
    }

    pub fn remove_block(&mut self, block_id: &str) {
        let mut keep_set = HashSet::new();
        for sess in &self.sessions {
            for win in &sess.windows {
                for (b, _) in win.layout.leaves() {
                    if b != block_id {
                        keep_set.insert(b);
                    }
                }
            }
        }
        let live: Vec<String> = keep_set.into_iter().collect();
        self.reconcile(&live);
    }

    pub fn remove_window(&mut self, session_id: &str, window_id: &str) -> Vec<String> {
        let mut removed_blocks = Vec::new();
        if let Some(sess) = self.sessions.iter_mut().find(|s| s.session_id == session_id) {
            if let Some(pos) = sess.windows.iter().position(|w| w.window_id == window_id) {
                let win = sess.windows.remove(pos);
                removed_blocks = win.layout.leaves().into_iter().map(|(id, _)| id).collect();
                if sess.active_window_id.as_deref() == Some(window_id) {
                    sess.active_window_id = sess.windows.get(pos.saturating_sub(1))
                        .or_else(|| sess.windows.first())
                        .map(|w| w.window_id.clone());
                }
            }
        }
        self.sessions.retain(|s| !s.windows.is_empty());
        removed_blocks
    }

    pub fn toggle_zoom(&mut self, session_id: &str, block_id: &str) {
        if let Some(sess) = self.sessions.iter_mut().find(|s| s.session_id == session_id) {
            for win in &mut sess.windows {
                if win.layout.leaves().iter().any(|(b, _)| b == block_id) {
                    if win.zoomed_block_id.as_deref() == Some(block_id) {
                        win.zoomed_block_id = None;
                    } else if win.layout.leaves().len() > 1 {
                        win.zoomed_block_id = Some(block_id.to_string());
                    }
                    win.focused_block_id = Some(block_id.to_string());
                    break;
                }
            }
        }
    }

    pub fn focus_block(&mut self, session_id: &str, block_id: &str) {
        if let Some(sess) = self.sessions.iter_mut().find(|s| s.session_id == session_id) {
            for win in &mut sess.windows {
                if win.layout.leaves().iter().any(|(b, _)| b == block_id) {
                    win.focused_block_id = Some(block_id.to_string());
                    sess.active_window_id = Some(win.window_id.clone());
                    break;
                }
            }
        }
    }

    pub fn swap_blocks(&mut self, session_id: &str, block_a: &str, block_b: &str) {
        if block_a == block_b {
            return;
        }
        if let Some(sess) = self.sessions.iter_mut().find(|s| s.session_id == session_id) {
            for win in &mut sess.windows {
                swap_in_layout(&mut win.layout, block_a, block_b);
            }
        }
    }

    pub fn move_block(
        &mut self,
        session_id: &str,
        block_id: &str,
        anchor_block_id: &str,
        direction: &str,
        side: &str,
    ) {
        if block_id == anchor_block_id {
            return;
        }
        let Some(sess) = self.sessions.iter_mut().find(|s| s.session_id == session_id) else {
            return;
        };
        // Verify both exist in this session
        let has_src = sess
            .windows
            .iter()
            .any(|w| w.layout.leaves().iter().any(|(b, _)| b == block_id));
        let has_dst = sess
            .windows
            .iter()
            .any(|w| w.layout.leaves().iter().any(|(b, _)| b == anchor_block_id));
        if !has_src || !has_dst {
            return;
        }

        // 1. Remove `block_id` from its current window
        let mut kept_windows = Vec::new();
        for mut win in std::mem::take(&mut sess.windows) {
            if win.layout.leaves().iter().any(|(b, _)| b == block_id) {
                if let Some(pruned) = remove_from_layout(&win.layout, block_id) {
                    win.layout = pruned;
                    if win.zoomed_block_id.as_deref() == Some(block_id) {
                        win.zoomed_block_id = None;
                    }
                    kept_windows.push(win);
                }
            } else {
                kept_windows.push(win);
            }
        }
        sess.windows = kept_windows;

        // 2. Insert `block_id` beside `anchor_block_id`
        for win in &mut sess.windows {
            if insert_split(&mut win.layout, anchor_block_id, block_id, direction, side) {
                win.focused_block_id = Some(block_id.to_string());
                win.zoomed_block_id = None;
                sess.active_window_id = Some(win.window_id.clone());
                break;
            }
        }
    }

    pub fn break_pane_to_new_window(&mut self, session_id: &str, block_id: &str) {
        let Some(sess) = self.sessions.iter_mut().find(|s| s.session_id == session_id) else {
            return;
        };
        // Only break if the block is in a multi-pane window
        let in_multi = sess.windows.iter().any(|w| {
            let leaves = w.layout.leaves();
            leaves.len() > 1 && leaves.iter().any(|(b, _)| b == block_id)
        });
        if !in_multi {
            return;
        }
        for win in &mut sess.windows {
            if win.layout.leaves().iter().any(|(b, _)| b == block_id) {
                if let Some(pruned) = remove_from_layout(&win.layout, block_id) {
                    win.layout = pruned;
                    if win.zoomed_block_id.as_deref() == Some(block_id) {
                        win.zoomed_block_id = None;
                    }
                }
                break;
            }
        }
        let wid = format!("hc-w-{}", short_id());
        sess.windows.push(HerdrWindow {
            window_id: wid.clone(),
            label: None,
            focused_block_id: Some(block_id.to_string()),
            zoomed_block_id: None,
            layout: leaf_node(block_id),
        });
        sess.active_window_id = Some(wid);
    }

    pub fn move_window(&mut self, session_id: &str, window_id: &str, before_window_id: Option<&str>) {
        let Some(sess) = self.sessions.iter_mut().find(|s| s.session_id == session_id) else {
            return;
        };
        let Some(from_idx) = sess.windows.iter().position(|w| w.window_id == window_id) else {
            return;
        };
        let win = sess.windows.remove(from_idx);
        if let Some(before) = before_window_id {
            if let Some(pos) = sess.windows.iter().position(|w| w.window_id == before) {
                sess.windows.insert(pos, win);
                return;
            }
        }
        sess.windows.push(win);
    }

    pub fn move_session(&mut self, session_id: &str, before_session_id: Option<&str>) {
        let Some(from_idx) = self.sessions.iter().position(|s| s.session_id == session_id) else {
            return;
        };
        let sess = self.sessions.remove(from_idx);
        if let Some(before) = before_session_id {
            if let Some(pos) = self.sessions.iter().position(|s| s.session_id == before) {
                self.sessions.insert(pos, sess);
                return;
            }
        }
        self.sessions.push(sess);
    }

    /// Project the client-side `herdr-core` layout into the exact Rex `SessionSummary` + `SessionView` types
    /// consumed by the GPUI workspace UI.
    pub fn to_rex_views(&self) -> (Vec<SessionSummary>, HashMap<String, SessionView>) {
        let mut summaries = Vec::with_capacity(self.sessions.len());
        let mut views = HashMap::with_capacity(self.sessions.len());

        for sess in &self.sessions {
            summaries.push(SessionSummary {
                session_id: sess.session_id.clone(),
                label: sess.label.clone(),
            });

            let windows: Vec<WindowView> = sess
                .windows
                .iter()
                .map(|w| {
                    let blocks: Vec<BlockInfo> = w
                        .layout
                        .leaves()
                        .into_iter()
                        .map(|(bid, _)| BlockInfo {
                            block_id: bid,
                            label: None,
                            creator_name: Some(TERMINAL_CREATOR.to_string()),
                            flavor: Some(SHELL_FLAVOR.to_string()),
                            host_id: None,
                            owner: None,
                        })
                        .collect();
                    WindowView {
                        window_id: w.window_id.clone(),
                        label: w.label.clone(),
                        focused_block_id: w.focused_block_id.clone(),
                        zoomed_block_id: w.zoomed_block_id.clone(),
                        layers: vec![Layer {
                            kind: "tiled".to_string(),
                            bounds: vec![0.0, 0.0, 1.0, 1.0],
                            layout: Some(w.layout.clone()),
                            blocks,
                        }],
                    }
                })
                .collect();

            views.insert(
                sess.session_id.clone(),
                SessionView {
                    revision: 1,
                    session_id: Some(sess.session_id.clone()),
                    label: Some(sess.label.clone()),
                    active_window_id: sess.active_window_id.clone(),
                    windows,
                },
            );
        }

        (summaries, views)
    }
}

fn short_id() -> String {
    let s = Uuid::new_v4().simple().to_string();
    s[..8].to_string()
}

fn leaf_node(block_id: &str) -> LayoutNode {
    LayoutNode {
        rect: vec![0.0, 0.0, 1.0, 1.0],
        split_id: None,
        block_id: Some(block_id.to_string()),
        split: None,
    }
}

fn prune_layout(node: &LayoutNode, live: &HashSet<&str>) -> Option<LayoutNode> {
    if let Some(split) = &node.split {
        let before = prune_layout(&split.before, live);
        let after = prune_layout(&split.after, live);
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
        if live.contains(bid.as_str()) {
            Some(node.clone())
        } else {
            None
        }
    } else {
        None
    }
}

fn remove_from_layout(node: &LayoutNode, target: &str) -> Option<LayoutNode> {
    if let Some(split) = &node.split {
        let before = remove_from_layout(&split.before, target);
        let after = remove_from_layout(&split.after, target);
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
    } else if node.block_id.as_deref() == Some(target) {
        None
    } else {
        Some(node.clone())
    }
}

fn insert_split(
    node: &mut LayoutNode,
    anchor_block_id: &str,
    new_block_id: &str,
    direction: &str,
    side: &str,
) -> bool {
    if let Some(split) = &mut node.split {
        return insert_split(&mut split.before, anchor_block_id, new_block_id, direction, side)
            || insert_split(&mut split.after, anchor_block_id, new_block_id, direction, side);
    }
    if node.block_id.as_deref() == Some(anchor_block_id) {
        let existing = leaf_node(anchor_block_id);
        let added = leaf_node(new_block_id);
        let (before, after) = if side == "before" {
            (added, existing)
        } else {
            (existing, added)
        };
        node.block_id = None;
        node.split_id = Some(format!("hc-sp-{}", short_id()));
        node.split = Some(LayoutSplit {
            direction: direction.to_string(),
            ratio: 0.5,
            before: Box::new(before),
            after: Box::new(after),
        });
        return true;
    }
    false
}

fn swap_in_layout(node: &mut LayoutNode, a: &str, b: &str) {
    if let Some(split) = &mut node.split {
        swap_in_layout(&mut split.before, a, b);
        swap_in_layout(&mut split.after, a, b);
    } else if let Some(bid) = &mut node.block_id {
        if bid == a {
            *bid = b.to_string();
        } else if bid == b {
            *bid = a.to_string();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reconciles_splits_moves_breaks_and_zooms_herdr_terminals() {
        let mut layout = HerdrHostLayout::default();
        layout.reconcile(&["t1".into(), "t2".into()]);
        assert_eq!(layout.sessions.len(), 1);
        assert_eq!(layout.sessions[0].windows.len(), 2);

        let sid = layout.sessions[0].session_id.clone();
        assert!(layout.split_block(&sid, "t1", "t3".into(), "horizontal"));
        assert_eq!(layout.sessions[0].windows[0].layout.leaves().len(), 2);

        layout.toggle_zoom(&sid, "t3");
        assert_eq!(layout.sessions[0].windows[0].zoomed_block_id.as_deref(), Some("t3"));

        layout.break_pane_to_new_window(&sid, "t3");
        assert_eq!(layout.sessions[0].windows.len(), 3);
        assert_eq!(layout.sessions[0].windows[0].layout.leaves().len(), 1);

        layout.move_block(&sid, "t3", "t2", "vertical", "after");
        assert_eq!(layout.sessions[0].windows.len(), 2);
        assert_eq!(layout.sessions[0].windows[1].layout.leaves().len(), 2);

        // Pruning a dead terminal collapses the split back to a single leaf
        layout.reconcile(&["t1".into(), "t2".into()]);
        assert_eq!(layout.sessions[0].windows[1].layout.leaves().len(), 1);
    }
}
