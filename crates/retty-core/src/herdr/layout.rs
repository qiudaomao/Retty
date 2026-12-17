use crate::herdr::compat::{fresh_herdr_app_id, fresh_sheprd_id, HerdrSessionOrigin};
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
    #[serde(default)]
    pub block_labels: HashMap<String, String>,
    /// Last Retty client that claimed/resized each terminal (`block_id -> "Retty (host · OS)"`).
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub block_owners: HashMap<String, String>,
}

fn default_explicit_name() -> bool {
    true
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HerdrSession {
    pub session_id: String,
    pub label: String,
    pub active_window_id: Option<String>,
    pub windows: Vec<HerdrWindow>,
    /// Which `herdr-core` protocol owns this session (`herdr-app` by default, `sheprd.spaces` if created by Sheprd).
    #[serde(default)]
    pub origin: HerdrSessionOrigin,
    /// `false` when loaded from an unnamed `herdr-app` space (`name: ""`) so write-backs preserve auto-naming.
    #[serde(default = "default_explicit_name")]
    pub explicit_name: bool,
    /// Workspace root folder (`space.folder` in `herdr-app` or `workspace.cwd` in `sheprd.spaces`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder: Option<String>,
    /// Preserves `custom: true/false` for `sheprd.spaces` workspaces.
    #[serde(default)]
    pub custom_label: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HerdrFloatingLayer {
    pub layer_id: String,
    pub bounds: [f64; 4],
    pub layout: LayoutNode,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HerdrWindow {
    pub window_id: String,
    pub label: Option<String>,
    pub focused_block_id: Option<String>,
    pub zoomed_block_id: Option<String>,
    pub layout: LayoutNode,
    #[serde(default)]
    pub floating: Vec<HerdrFloatingLayer>,
}

impl HerdrWindow {
    fn all_block_ids(&self) -> Vec<String> {
        let mut out: Vec<String> = self.layout.leaves().into_iter().map(|(id, _)| id).collect();
        for fl in &self.floating {
            out.extend(fl.layout.leaves().into_iter().map(|(id, _)| id));
        }
        out
    }

    fn contains_block(&self, block_id: &str) -> bool {
        self.layout.leaves().iter().any(|(b, _)| b == block_id)
            || self
                .floating
                .iter()
                .any(|fl| fl.layout.leaves().iter().any(|(b, _)| b == block_id))
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct LayoutStoreFile {
    hosts: HashMap<String, HerdrHostLayout>,
}

fn layout_file_lock() -> &'static std::sync::Mutex<()> {
    static LOCK: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();
    LOCK.get_or_init(|| std::sync::Mutex::new(()))
}

impl HerdrHostLayout {
    fn store_path() -> PathBuf {
        let base = dirs::config_dir().unwrap_or_else(|| PathBuf::from("."));
        base.join("retty").join("herdr_layouts.json")
    }

    pub fn load_for_host(host_id: &str) -> Self {
        let _guard = layout_file_lock().lock().ok();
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
        let _guard = layout_file_lock().lock().ok();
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
        let _guard = layout_file_lock().lock().ok();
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

        // 1. Prune removed/finished terminals AND deduplicate any terminal accidentally placed
        //    in multiple windows (e.g. from a `terminal.created` event racing with `add_session`),
        //    iterating in reverse so newer user-created sessions keep ownership over auto-reconciled Default tabs.
        let mut seen_blocks: HashSet<String> = HashSet::new();
        for sess in self.sessions.iter_mut().rev() {
            let mut kept_windows = Vec::new();
            for mut win in std::mem::take(&mut sess.windows).into_iter().rev() {
                let mut allowed: HashSet<&str> = HashSet::new();
                for bid in win.all_block_ids() {
                    if live_set.contains(bid.as_str()) && !seen_blocks.contains(&bid) {
                        if let Some(&live_ref) = live_set.get(bid.as_str()) {
                            allowed.insert(live_ref);
                        }
                    }
                }
                win.layout = prune_layout(&win.layout, &allowed).unwrap_or_else(empty_layout);
                let mut kept_floating = Vec::new();
                for mut fl in std::mem::take(&mut win.floating) {
                    if let Some(pruned) = prune_layout(&fl.layout, &allowed) {
                        fl.layout = pruned;
                        kept_floating.push(fl);
                    }
                }
                win.floating = kept_floating;
                let leaves = win.all_block_ids();
                if !leaves.is_empty() {
                    for bid in &leaves {
                        seen_blocks.insert(bid.clone());
                    }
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
                        .is_some_and(|z| !win.layout.leaves().iter().any(|(l, _)| l == z))
                    {
                        win.zoomed_block_id = None;
                    }
                    kept_windows.push(win);
                }
            }
            kept_windows.reverse();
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
        self.block_owners.retain(|bid, _| live_set.contains(bid.as_str()));

        // 2. Collect already-mapped addresses
        let mut mapped: HashSet<String> = HashSet::new();
        for sess in &self.sessions {
            for win in &sess.windows {
                for bid in win.all_block_ids() {
                    mapped.insert(bid);
                }
            }
        }

        // 3. Add any unmapped live terminals to `"hc-default"` (creating `"Default"` if needed)
        //    so unmapped CLI terminals never pollute `Sheprd` or `HerdrApp` workspaces.
        let unmapped: Vec<&String> = live_addresses
            .iter()
            .filter(|addr| !mapped.contains(addr.as_str()))
            .collect();
        if !unmapped.is_empty() {
            let def_idx = if let Some(idx) = self
                .sessions
                .iter()
                .position(|s| s.session_id == "hc-default")
            {
                idx
            } else {
                self.sessions.push(HerdrSession {
                    session_id: "hc-default".to_string(),
                    label: "Default".to_string(),
                    active_window_id: None,
                    windows: Vec::new(),
                    origin: HerdrSessionOrigin::RettyFallback,
                    explicit_name: true,
                    folder: None,
                    custom_label: false,
                });
                self.sessions.len() - 1
            };
            let sess = &mut self.sessions[def_idx];
            for addr in unmapped {
                let wid = format!("hc-w-{}", short_id());
                sess.windows.push(HerdrWindow {
                    window_id: wid.clone(),
                    label: None,
                    focused_block_id: Some(addr.clone()),
                    zoomed_block_id: None,
                    layout: leaf_node(addr),
                    floating: Vec::new(),
                });
                if sess.active_window_id.is_none() {
                    sess.active_window_id = Some(wid);
                }
            }
        }
    }

    /// Record which Retty peer client currently owns sizing for `block_id`.
    /// Returns `true` only when the recorded owner actually changed (avoids redundant `doc.set` writes).
    pub fn set_block_owner(&mut self, block_id: &str, owner: String) -> bool {
        if self.block_owners.get(block_id).map(String::as_str) == Some(owner.as_str()) {
            return false;
        }
        self.block_owners.insert(block_id.to_string(), owner);
        true
    }

    /// Return the session_id owning `block_id`, if any.
    pub fn session_of_block(&self, block_id: &str) -> Option<String> {
        for sess in &self.sessions {
            for win in &sess.windows {
                if win.contains_block(block_id) {
                    return Some(sess.session_id.clone());
                }
            }
        }
        None
    }

    /// Return the originating protocol of `session_id`, if present.
    pub fn session_origin(&self, session_id: &str) -> Option<HerdrSessionOrigin> {
        self.sessions
            .iter()
            .find(|s| s.session_id == session_id)
            .map(|s| s.origin)
    }

    /// Return `(session_id, origin)` for the session owning `block_id`, if present.
    pub fn session_and_origin_of_block(
        &self,
        block_id: &str,
    ) -> Option<(String, HerdrSessionOrigin)> {
        for sess in &self.sessions {
            for win in &sess.windows {
                if win.contains_block(block_id) {
                    return Some((sess.session_id.clone(), sess.origin));
                }
            }
        }
        None
    }

    fn new_window_id_for(origin: HerdrSessionOrigin) -> String {
        match origin {
            HerdrSessionOrigin::HerdrApp => fresh_herdr_app_id("tb"),
            HerdrSessionOrigin::Sheprd => fresh_sheprd_id("tab"),
            HerdrSessionOrigin::RettyFallback => format!("hc-w-{}", short_id()),
        }
    }

    pub fn add_session(&mut self, label: Option<String>, terminal_addr: String) -> String {
        // Remove any ghost copy that `events.subscribe` -> `reconcile` may have auto-placed in Default.
        self.remove_block(&terminal_addr);
        // New sessions created in Retty default to official `herdr-app` format (`sp...` / `tb...`).
        let sid = fresh_herdr_app_id("sp");
        let wid = fresh_herdr_app_id("tb");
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
                floating: Vec::new(),
            }],
            origin: HerdrSessionOrigin::HerdrApp,
            explicit_name: true,
            folder: None,
            custom_label: true,
        });
        sid
    }

    pub fn add_window(&mut self, session_id: &str, terminal_addr: String) -> Option<String> {
        self.remove_block(&terminal_addr);
        let idx = self
            .sessions
            .iter()
            .position(|s| s.session_id == session_id)
            .or_else(|| (!self.sessions.is_empty()).then_some(0))?;
        let sess = &mut self.sessions[idx];
        let wid = Self::new_window_id_for(sess.origin);
        sess.windows.push(HerdrWindow {
            window_id: wid.clone(),
            label: None,
            focused_block_id: Some(terminal_addr.clone()),
            zoomed_block_id: None,
            layout: leaf_node(&terminal_addr),
            floating: Vec::new(),
        });
        sess.active_window_id = Some(wid.clone());
        Some(wid)
    }

    pub fn add_floating_layer(
        &mut self,
        session_id: &str,
        window_id: Option<&str>,
        terminal_addr: String,
        bounds: [f64; 4],
    ) -> Option<String> {
        self.remove_block(&terminal_addr);
        let sess_idx = self
            .sessions
            .iter()
            .position(|s| s.session_id == session_id)
            .or_else(|| if self.sessions.is_empty() { None } else { Some(0) })?;
        let sess = &mut self.sessions[sess_idx];
        let target_wid = window_id
            .map(String::from)
            .or_else(|| sess.active_window_id.clone());
        let win_idx = target_wid
            .as_deref()
            .and_then(|wid| sess.windows.iter().position(|w| w.window_id == wid))
            .or_else(|| if sess.windows.is_empty() { None } else { Some(0) })?;
        let win = &mut sess.windows[win_idx];
        let lid = format!("hc-fl-{}", short_id());
        win.floating.push(HerdrFloatingLayer {
            layer_id: lid.clone(),
            bounds,
            layout: leaf_node(&terminal_addr),
        });
        win.focused_block_id = Some(terminal_addr);
        win.zoomed_block_id = None;
        Some(lid)
    }

    pub fn float_block(&mut self, session_id: &str, block_id: &str, bounds: [f64; 4]) -> bool {
        let Some(sess) = self.sessions.iter_mut().find(|s| s.session_id == session_id) else {
            return false;
        };
        for win in &mut sess.windows {
            if win.layout.leaves().iter().any(|(b, _)| b == block_id) {
                win.layout = remove_from_layout(&win.layout, block_id).unwrap_or_else(empty_layout);
                if win.zoomed_block_id.as_deref() == Some(block_id) {
                    win.zoomed_block_id = None;
                }
                let lid = format!("hc-fl-{}", short_id());
                win.floating.push(HerdrFloatingLayer {
                    layer_id: lid,
                    bounds,
                    layout: leaf_node(block_id),
                });
                win.focused_block_id = Some(block_id.to_string());
                return true;
            }
        }
        false
    }

    pub fn unfloat_block(&mut self, session_id: &str, block_id: &str) -> bool {
        let Some(sess) = self.sessions.iter_mut().find(|s| s.session_id == session_id) else {
            return false;
        };
        for win in &mut sess.windows {
            let mut found = false;
            let mut kept_fl = Vec::new();
            for mut fl in std::mem::take(&mut win.floating) {
                if fl.layout.leaves().iter().any(|(b, _)| b == block_id) {
                    found = true;
                    if let Some(pruned) = remove_from_layout(&fl.layout, block_id) {
                        fl.layout = pruned;
                        kept_fl.push(fl);
                    }
                } else {
                    kept_fl.push(fl);
                }
            }
            win.floating = kept_fl;
            if found {
                let tiled_leaves = win.layout.leaves();
                if let Some((anchor, _)) = tiled_leaves.last() {
                    insert_split(&mut win.layout, anchor, block_id, "horizontal", "after");
                } else {
                    win.layout = leaf_node(block_id);
                }
                win.focused_block_id = Some(block_id.to_string());
                win.zoomed_block_id = None;
                return true;
            }
        }
        false
    }

    pub fn raise_layer(&mut self, session_id: &str, layer_id: &str) -> bool {
        if let Some(sess) = self.sessions.iter_mut().find(|s| s.session_id == session_id) {
            for win in &mut sess.windows {
                if let Some(pos) = win.floating.iter().position(|fl| fl.layer_id == layer_id) {
                    if pos + 1 == win.floating.len() {
                        return false;
                    }
                    let item = win.floating.remove(pos);
                    win.floating.push(item);
                    return true;
                }
            }
        }
        false
    }

    pub fn resize_layer(&mut self, session_id: &str, layer_id: &str, bounds: [f64; 4]) -> bool {
        if let Some(sess) = self.sessions.iter_mut().find(|s| s.session_id == session_id) {
            for win in &mut sess.windows {
                if let Some(fl) = win.floating.iter_mut().find(|fl| fl.layer_id == layer_id) {
                    fl.bounds = bounds;
                    return true;
                }
            }
        }
        false
    }

    pub fn split_block(
        &mut self,
        session_id: &str,
        anchor_block_id: &str,
        new_block_id: String,
        direction: &str,
    ) -> bool {
        if new_block_id != anchor_block_id {
            self.remove_block(&new_block_id);
        }
        let Some(sess) = self.sessions.iter_mut().find(|s| s.session_id == session_id) else {
            return false;
        };
        for win in &mut sess.windows {
            if insert_split(&mut win.layout, anchor_block_id, &new_block_id, direction, "after") {
                win.focused_block_id = Some(new_block_id);
                win.zoomed_block_id = None;
                return true;
            }
            for fl in &mut win.floating {
                if insert_split(&mut fl.layout, anchor_block_id, &new_block_id, direction, "after") {
                    win.focused_block_id = Some(new_block_id);
                    return true;
                }
            }
        }
        false
    }

    pub fn remove_block(&mut self, block_id: &str) {
        let mut keep_set = HashSet::new();
        for sess in &self.sessions {
            for win in &sess.windows {
                for b in win.all_block_ids() {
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
                removed_blocks = win.all_block_ids();
                if sess.active_window_id.as_deref() == Some(window_id) {
                    sess.active_window_id = sess.windows.get(pos.saturating_sub(1))
                        .or_else(|| sess.windows.first())
                        .map(|w| w.window_id.clone());
                }
            }
        }
        self.sessions.retain(|s| !s.windows.is_empty());
        for bid in &removed_blocks {
            self.block_owners.remove(bid);
        }
        removed_blocks
    }

    pub fn remove_session(&mut self, session_id: &str) -> Vec<String> {
        let mut removed_blocks = Vec::new();
        if let Some(pos) = self.sessions.iter().position(|s| s.session_id == session_id) {
            let sess = self.sessions.remove(pos);
            for win in sess.windows {
                removed_blocks.extend(win.all_block_ids());
            }
        }
        for bid in &removed_blocks {
            self.block_owners.remove(bid);
        }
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
                if win.contains_block(block_id) {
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
        let wid = Self::new_window_id_for(sess.origin);
        sess.windows.push(HerdrWindow {
            window_id: wid.clone(),
            label: None,
            focused_block_id: Some(block_id.to_string()),
            zoomed_block_id: None,
            layout: leaf_node(block_id),
            floating: Vec::new(),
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

    pub fn rename_session(&mut self, session_id: &str, label: &str) -> bool {
        let trimmed = label.trim();
        if let Some(sess) = self.sessions.iter_mut().find(|s| s.session_id == session_id) {
            sess.label = if trimmed.is_empty() {
                "Default".to_string()
            } else {
                trimmed.to_string()
            };
            sess.explicit_name = true;
            sess.custom_label = true;
            return true;
        }
        false
    }

    pub fn rename_window(&mut self, session_id: &str, window_id: &str, label: &str) -> bool {
        let trimmed = label.trim();
        if let Some(sess) = self.sessions.iter_mut().find(|s| s.session_id == session_id) {
            if let Some(win) = sess.windows.iter_mut().find(|w| w.window_id == window_id) {
                win.label = if trimmed.is_empty() {
                    None
                } else {
                    Some(trimmed.to_string())
                };
                return true;
            }
        }
        false
    }

    pub fn rename_block(&mut self, block_id: &str, label: &str) -> bool {
        let trimmed = label.trim();
        if trimmed.is_empty() {
            self.block_labels.remove(block_id).is_some()
        } else {
            self.block_labels
                .insert(block_id.to_string(), trimmed.to_string());
            true
        }
    }

    pub fn resize_pane(
        &mut self,
        session_id: &str,
        direction: &str,
        before_block_id: &str,
        after_block_id: &str,
        ratio: f64,
    ) -> bool {
        let clamped = ratio.clamp(0.1, 0.9);
        let Some(sess) = self.sessions.iter_mut().find(|s| s.session_id == session_id) else {
            return false;
        };
        for win in &mut sess.windows {
            if resize_split_in_node(&mut win.layout, direction, before_block_id, after_block_id, clamped) {
                return true;
            }
            for fl in &mut win.floating {
                if resize_split_in_node(&mut fl.layout, direction, before_block_id, after_block_id, clamped) {
                    return true;
                }
            }
        }
        false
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
                sync_tag: (sess.origin == HerdrSessionOrigin::Sheprd)
                    .then(|| "sheprd".to_string()),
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
                            label: self.block_labels.get(&bid).cloned(),
                            owner: self.block_owners.get(&bid).cloned(),
                            block_id: bid,
                            creator_name: Some(TERMINAL_CREATOR.to_string()),
                            flavor: Some(SHELL_FLAVOR.to_string()),
                            host_id: None,
                        })
                        .collect();
                    let mut layers = vec![Layer {
                        layer_id: Some(format!("tiled-{}", w.window_id)),
                        kind: "tiled".to_string(),
                        state: Some("normal".to_string()),
                        bounds: vec![0.0, 0.0, 1.0, 1.0],
                        layout: (!blocks.is_empty()).then(|| w.layout.clone()),
                        blocks,
                    }];
                    for fl in &w.floating {
                        let fl_blocks: Vec<BlockInfo> = fl
                            .layout
                            .leaves()
                            .into_iter()
                            .map(|(bid, _)| BlockInfo {
                                label: self.block_labels.get(&bid).cloned(),
                                owner: self.block_owners.get(&bid).cloned(),
                                block_id: bid,
                                creator_name: Some(TERMINAL_CREATOR.to_string()),
                                flavor: Some(SHELL_FLAVOR.to_string()),
                                host_id: None,
                            })
                            .collect();
                        layers.push(Layer {
                            layer_id: Some(fl.layer_id.clone()),
                            kind: "floating".to_string(),
                            state: Some("normal".to_string()),
                            bounds: fl.bounds.to_vec(),
                            layout: Some(fl.layout.clone()),
                            blocks: fl_blocks,
                        });
                    }
                    WindowView {
                        window_id: w.window_id.clone(),
                        label: w.label.clone(),
                        focused_block_id: w.focused_block_id.clone(),
                        zoomed_block_id: w.zoomed_block_id.clone(),
                        layers,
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

fn empty_layout() -> LayoutNode {
    LayoutNode {
        rect: vec![0.0, 0.0, 1.0, 1.0],
        split_id: None,
        block_id: None,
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

fn node_contains_block(node: &LayoutNode, block_id: &str) -> bool {
    if let Some(split) = &node.split {
        node_contains_block(&split.before, block_id) || node_contains_block(&split.after, block_id)
    } else {
        node.block_id.as_deref() == Some(block_id)
    }
}

fn resize_split_in_node(
    node: &mut LayoutNode,
    direction: &str,
    before_block_id: &str,
    after_block_id: &str,
    ratio: f64,
) -> bool {
    let Some(split) = &mut node.split else {
        return false;
    };
    // Search innermost matching split first
    if resize_split_in_node(&mut split.before, direction, before_block_id, after_block_id, ratio)
        || resize_split_in_node(&mut split.after, direction, before_block_id, after_block_id, ratio)
    {
        return true;
    }
    if split.direction == direction
        && node_contains_block(&split.before, before_block_id)
        && node_contains_block(&split.after, after_block_id)
    {
        split.ratio = ratio;
        return true;
    }
    false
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

    #[test]
    fn supports_floating_layers_float_unfloat_raise_and_resize() {
        let mut layout = HerdrHostLayout::default();
        layout.reconcile(&["t1".into()]);
        let sid = layout.sessions[0].session_id.clone();
        let wid = layout.sessions[0].windows[0].window_id.clone();

        // Directly add a floating pane to the active window
        let lid1 = layout
            .add_floating_layer(&sid, Some(&wid), "f1".into(), [0.15, 0.12, 0.68, 0.72])
            .expect("add floating layer");
        assert_eq!(layout.sessions[0].windows[0].floating.len(), 1);

        // Float the tiled pane t1 as a second floating layer
        assert!(layout.float_block(&sid, "t1", [0.20, 0.16, 0.60, 0.65]));
        assert_eq!(layout.sessions[0].windows[0].layout.leaves().len(), 0);
        assert_eq!(layout.sessions[0].windows[0].floating.len(), 2);

        // Raise lid1 above t1's floating layer & resize it
        assert!(layout.raise_layer(&sid, &lid1));
        assert_eq!(layout.sessions[0].windows[0].floating.last().unwrap().layer_id, lid1);
        assert!(layout.resize_layer(&sid, &lid1, [0.10, 0.10, 0.50, 0.50]));
        assert_eq!(
            layout.sessions[0].windows[0].floating.last().unwrap().bounds,
            [0.10, 0.10, 0.50, 0.50]
        );

        // Project to Rex SessionView and verify WindowView helpers
        let (_, views) = layout.to_rex_views();
        let win_view = &views[&sid].windows[0];
        assert!(win_view.tiled_layout().is_none());
        assert_eq!(win_view.floating_layers().len(), 2);
        assert!(win_view.is_block_floating("f1"));
        assert!(win_view.is_block_floating("t1"));

        // Dock t1 back into the tiled layer
        assert!(layout.unfloat_block(&sid, "t1"));
        assert_eq!(layout.sessions[0].windows[0].layout.leaves().len(), 1);
        assert_eq!(layout.sessions[0].windows[0].floating.len(), 1);
        let (_, views2) = layout.to_rex_views();
        let win_view2 = &views2[&sid].windows[0];
        assert!(win_view2.tiled_layout().is_some());
        assert!(!win_view2.is_block_floating("t1"));
        assert!(win_view2.is_block_floating("f1"));
        assert_eq!(win_view2.first_tiled_block_id().as_deref(), Some("t1"));
    }

    #[test]
    fn renames_sessions_windows_and_blocks_and_projects_labels() {
        let mut layout = HerdrHostLayout::default();
        layout.reconcile(&["t1".into()]);
        let sid = layout.sessions[0].session_id.clone();
        let wid = layout.sessions[0].windows[0].window_id.clone();

        assert!(layout.rename_session(&sid, "我的会话"));
        assert!(layout.rename_window(&sid, &wid, "主标签页"));
        assert!(layout.rename_block("t1", "构建日志"));

        let (summaries, views) = layout.to_rex_views();
        assert_eq!(summaries[0].label, "我的会话");
        let win = &views[&sid].windows[0];
        assert_eq!(win.label.as_deref(), Some("主标签页"));
        assert_eq!(win.blocks()[0].label.as_deref(), Some("构建日志"));

        // Clearing labels resets to default
        assert!(layout.rename_window(&sid, &wid, "   "));
        assert!(layout.rename_block("t1", ""));
        let (_, views2) = layout.to_rex_views();
        assert!(views2[&sid].windows[0].label.is_none());
        assert!(views2[&sid].windows[0].blocks()[0].label.is_none());
    }

    #[test]
    fn resizes_innermost_matching_split_ratio() {
        let mut layout = HerdrHostLayout::default();
        layout.reconcile(&["t1".into()]);
        let sid = layout.sessions[0].session_id.clone();
        assert!(layout.split_block(&sid, "t1", "t2".into(), "horizontal"));
        assert!(layout.split_block(&sid, "t2", "t3".into(), "vertical"));

        assert!(layout.resize_pane(&sid, "horizontal", "t1", "t2", 0.65));
        assert!(layout.resize_pane(&sid, "vertical", "t2", "t3", 0.30));

        let root_split = layout.sessions[0].windows[0].layout.split.as_ref().unwrap();
        assert!((root_split.ratio - 0.65).abs() < 1e-6);
        let right_split = root_split.after.split.as_ref().unwrap();
        assert!((right_split.ratio - 0.30).abs() < 1e-6);
    }

    #[test]
    fn deduplicates_raced_terminal_creation_across_sessions_and_reconcile() {
        // Simulate event race: `terminal.created(t109)` triggers `reconcile` BEFORE `add_session` runs.
        let mut layout = HerdrHostLayout::default();
        layout.reconcile(&["t2".into(), "t4".into(), "t109".into()]);
        assert_eq!(layout.sessions[0].windows.len(), 3);

        let s2 = layout.add_session(Some("Session 2".into()), "t109".into());
        // `t109` must live ONLY in Session 2, never duplicated in Default!
        assert_eq!(layout.sessions.len(), 2);
        assert_eq!(layout.sessions[0].windows.len(), 2);
        assert!(!layout.sessions[0].windows.iter().any(|w| w.contains_block("t109")));
        assert_eq!(layout.sessions[1].session_id, s2);
        assert!(layout.sessions[1].windows[0].contains_block("t109"));

        // Self-healing: if a saved layout already had a duplicate block in Default + Session 2,
        // `reconcile` removes the stale Default copy and keeps Session 2's ownership.
        layout.sessions[0].windows.push(HerdrWindow {
            window_id: "hc-w-ghost".into(),
            label: None,
            focused_block_id: Some("t109".into()),
            zoomed_block_id: None,
            layout: leaf_node("t109"),
            floating: Vec::new(),
        });
        layout.reconcile(&["t2".into(), "t4".into(), "t109".into()]);
        assert_eq!(layout.sessions[0].windows.len(), 2);
        assert!(!layout.sessions[0].windows.iter().any(|w| w.contains_block("t109")));
        assert!(layout.sessions[1].windows[0].contains_block("t109"));
    }

    #[test]
    fn remove_session_collects_all_blocks_and_cleans_owners() {
        let mut layout = HerdrHostLayout::default();
        let s1 = layout.add_session(Some("Work".into()), "t1".into());
        let _w2 = layout.add_window(&s1, "t2".into()).unwrap();
        let _fl = layout.add_floating_layer(&s1, None, "t3".into(), [0.1, 0.1, 0.5, 0.5]);
        let s2 = layout.add_session(Some("Other".into()), "t4".into());
        layout.set_block_owner("t1", "Retty (Mac · macOS)".into());
        layout.set_block_owner("t4", "Retty (Win · Windows)".into());

        let removed = layout.remove_session(&s1);
        assert_eq!(removed.len(), 3);
        assert!(removed.contains(&"t1".to_string()));
        assert!(removed.contains(&"t2".to_string()));
        assert!(removed.contains(&"t3".to_string()));
        assert!(!layout.block_owners.contains_key("t1"));
        assert!(layout.block_owners.contains_key("t4"));
        assert_eq!(layout.sessions.len(), 1);
        assert_eq!(layout.sessions[0].session_id, s2);

        // Closing the last window in s2 also automatically removes s2
        let w_last = layout.sessions[0].windows[0].window_id.clone();
        let removed_last = layout.remove_window(&s2, &w_last);
        assert_eq!(removed_last, vec!["t4".to_string()]);
        assert!(layout.sessions.is_empty());
    }
}
