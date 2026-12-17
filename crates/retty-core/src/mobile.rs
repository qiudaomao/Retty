//! Mobile-oriented helpers shared across iOS and Android clients (compact 2-level pane flattening,
//! tab/pane metadata projection, and deterministic ordering).

use crate::rex::protocol::{LayoutNode, WindowView};
use crate::state::host::{
    block_title_with_label, pretty_path, program_name, representative_block, window_title,
    HostSnapshot,
};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrderedPaneRef {
    pub host_id: String,
    pub session_id: String,
    pub window_id: String,
    pub window_index: usize,
    pub window_count: usize,
    pub window_title: String,
    pub block_id: String,
    pub pane_title: String,
    pub program: String,
    pub pwd: Option<String>,
    pub status_state: Option<String>,
    pub unseen: bool,
    pub is_floating: bool,
    pub pane_index_in_window: usize,
    pub panes_in_window: usize,
    pub global_index: usize,
    pub total_panes: usize,
}

fn collect_layout_blocks(node: &LayoutNode, out: &mut Vec<String>, seen: &mut HashSet<String>) {
    if let Some(id) = node.block_id.as_ref() {
        if seen.insert(id.clone()) {
            out.push(id.clone());
        }
        return;
    }
    if let Some(split) = node.split.as_ref() {
        collect_layout_blocks(&split.before, out, seen);
        collect_layout_blocks(&split.after, out, seen);
    }
}

/// Collect panes in a single `WindowView` in deterministic visual order:
/// tiled layout tree (before -> after) followed by any remaining tiled blocks, then floating blocks.
pub fn ordered_window_panes(win: &WindowView) -> Vec<(String, Option<String>, bool)> {
    let mut result = Vec::new();
    let mut seen = HashSet::new();

    for layer in &win.layers {
        let is_floating = layer.kind == "floating";
        if !is_floating {
            if let Some(layout) = layer.layout.as_ref() {
                let mut tree_ids = Vec::new();
                collect_layout_blocks(layout, &mut tree_ids, &mut seen);
                for id in tree_ids {
                    let label = layer
                        .blocks
                        .iter()
                        .find(|b| b.block_id == id)
                        .and_then(|b| b.label.clone());
                    result.push((id, label, false));
                }
            }
        }
        for b in &layer.blocks {
            if seen.insert(b.block_id.clone()) {
                result.push((b.block_id.clone(), b.label.clone(), is_floating));
            }
        }
    }
    result
}

/// Flatten all panes across all tabs (`windows`) of a session into a deterministic horizontal
/// swipe sequence for compact/phone Level 2 navigation.
pub fn ordered_session_panes(snap: &HostSnapshot, session_id: &str) -> Vec<OrderedPaneRef> {
    let Some(view) = snap.views.get(session_id) else {
        return Vec::new();
    };
    let window_count = view.windows.len();
    let mut out = Vec::new();

    for (w_idx, win) in view.windows.iter().enumerate() {
        let rep_meta = representative_block(win, &snap.blocks).and_then(|id| snap.blocks.get(&id));
        let w_title = window_title(win, rep_meta);
        let panes = ordered_window_panes(win);
        let panes_in_window = panes.len();

        for (p_idx, (block_id, custom_label, is_floating)) in panes.into_iter().enumerate() {
            let meta = snap.blocks.get(&block_id);
            let p_title = block_title_with_label(custom_label.as_deref(), meta);
            let prog = program_name(meta);
            let pwd = pretty_path(meta.and_then(|m| m.pwd.as_deref()));
            let status_state = meta.and_then(|m| m.top_status()).map(|s| s.state.clone());
            let unseen = meta.map(|m| m.unseen).unwrap_or(false);

            out.push(OrderedPaneRef {
                host_id: snap.config.id.clone(),
                session_id: session_id.to_string(),
                window_id: win.window_id.clone(),
                window_index: w_idx,
                window_count,
                window_title: w_title.clone(),
                block_id,
                pane_title: p_title,
                program: prog,
                pwd,
                status_state,
                unseen,
                is_floating,
                pane_index_in_window: p_idx,
                panes_in_window,
                global_index: 0,
                total_panes: 0,
            });
        }
    }

    let total = out.len();
    for (idx, item) in out.iter_mut().enumerate() {
        item.global_index = idx;
        item.total_panes = total;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::HostConfig;
    use crate::rex::protocol::{BlockInfo, Layer, LayoutSplit, SessionView};

    #[test]
    fn flattens_panes_across_multiple_tabs_in_visual_order() {
        let mut snap = HostSnapshot::new(HostConfig::local_default());
        let leaf = |id: &str| LayoutNode {
            rect: vec![0.0, 0.0, 1.0, 1.0],
            split_id: None,
            block_id: Some(id.into()),
            split: None,
        };
        let w1 = WindowView {
            window_id: "w1".into(),
            label: Some("Tab 1".into()),
            focused_block_id: Some("p1".into()),
            zoomed_block_id: None,
            layers: vec![Layer {
                kind: "tiled".into(),
                layout: Some(LayoutNode {
                    rect: vec![0.0, 0.0, 1.0, 1.0],
                    split_id: Some("s1".into()),
                    block_id: None,
                    split: Some(LayoutSplit {
                        direction: "horizontal".into(),
                        ratio: 0.5,
                        before: Box::new(leaf("p1")),
                        after: Box::new(leaf("p2")),
                    }),
                }),
                blocks: vec![
                    BlockInfo { block_id: "p2".into(), ..Default::default() },
                    BlockInfo { block_id: "p1".into(), ..Default::default() },
                ],
                ..Default::default()
            }],
        };
        let w2 = WindowView {
            window_id: "w2".into(),
            label: Some("Tab 2".into()),
            focused_block_id: Some("p3".into()),
            zoomed_block_id: None,
            layers: vec![Layer {
                kind: "tiled".into(),
                layout: Some(leaf("p3")),
                blocks: vec![BlockInfo { block_id: "p3".into(), ..Default::default() }],
                ..Default::default()
            }],
        };
        snap.views.insert(
            "s1".into(),
            SessionView {
                session_id: Some("s1".into()),
                label: Some("Main".into()),
                active_window_id: Some("w1".into()),
                windows: vec![w1, w2],
                ..Default::default()
            },
        );

        let ordered = ordered_session_panes(&snap, "s1");
        let ids: Vec<&str> = ordered.iter().map(|p| p.block_id.as_str()).collect();
        assert_eq!(ids, vec!["p1", "p2", "p3"]);
        assert_eq!(ordered[0].window_id, "w1");
        assert_eq!(ordered[1].window_id, "w1");
        assert_eq!(ordered[2].window_id, "w2");
        assert_eq!(ordered[2].global_index, 2);
        assert_eq!(ordered[2].total_panes, 3);
    }
}
