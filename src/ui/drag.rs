use crate::ui::theme::{program_badge, Theme};
use gpui::{div, prelude::*, px, rgb, rgba, Context, IntoElement, Render, SharedString, Window};

/// Drag payload when reordering configured hosts in Settings -> Hosts.
#[derive(Clone, Debug)]
pub struct DragHost {
    pub host_id: String,
    pub label: String,
}

/// Drag payload when reordering a session within the same host in the sidebar.
#[derive(Clone, Debug)]
pub struct DragSession {
    pub host_id: String,
    pub session_id: String,
    pub label: String,
}

/// Drag payload when reordering a horizontal tab within the active session.
#[derive(Clone, Debug)]
pub struct DragTab {
    pub host_id: String,
    pub session_id: String,
    pub window_id: String,
    pub title: String,
    pub program: String,
}

/// Drag payload when dragging a pane header to another tab, "+", or another split pane.
#[derive(Clone, Debug)]
pub struct DragPane {
    pub host_id: String,
    pub session_id: String,
    pub source_window_id: String,
    pub block_id: String,
    pub title: String,
    pub program: String,
}

/// Floating GPU-rendered ghost pill that follows the cursor during drag-and-drop.
pub struct DragGhostView {
    pub title: SharedString,
    pub subtitle: SharedString,
    pub program: Option<String>,
    pub theme: Theme,
}

impl Render for DragGhostView {
    fn render(&mut self, window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        crate::ui::glyphs::set_render_scale_factor(window.scale_factor());
        let t = self.theme;
        div()
            .px(px(11.0))
            .py(px(6.0))
            .rounded(px(8.0))
            .bg(rgba((t.sidebar_active << 8) | 0xEA))
            .border_1()
            .border_color(rgb(t.accent))
            .shadow_md()
            .flex()
            .items_center()
            .gap(px(7.0))
            .when_some(self.program.as_deref(), |el, p| el.child(program_badge(p, &t)))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .text_size(px(12.0))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(rgb(t.text))
                            .child(self.title.clone()),
                    )
                    .child(
                        div()
                            .text_size(px(10.0))
                            .text_color(rgb(t.accent))
                            .child(self.subtitle.clone()),
                    ),
            )
    }
}

/// Compute Rex `before_id` for inserting `dragged_id` before or after `target_id`.
/// Returns `None` if the move is a no-op; `Some(before_id)` otherwise (`None` inner = move to end).
pub fn compute_reorder_before(
    ordered_ids: &[String],
    dragged_id: &str,
    target_id: &str,
    insert_after: bool,
) -> Option<Option<String>> {
    let drag_idx = ordered_ids.iter().position(|id| id == dragged_id)?;
    let target_idx = ordered_ids.iter().position(|id| id == target_id)?;
    if drag_idx == target_idx {
        return None;
    }
    let slot = if insert_after { target_idx + 1 } else { target_idx };
    if slot == drag_idx || slot == drag_idx + 1 {
        return None;
    }
    Some(ordered_ids.get(slot).cloned())
}

/// Directional drag-to-sort helper: dragging an item forward/downward onto a later target inserts
/// AFTER that target (so dragging onto the last item moves it to the very end, returning `Some(None)`),
/// while dragging backward/upward onto an earlier target inserts BEFORE it.
pub fn should_insert_after(ordered_ids: &[String], dragged_id: &str, target_id: &str) -> bool {
    match (
        ordered_ids.iter().position(|id| id == dragged_id),
        ordered_ids.iter().position(|id| id == target_id),
    ) {
        (Some(d), Some(t)) => d < t,
        _ => false,
    }
}

pub fn compute_smart_reorder_before(
    ordered_ids: &[String],
    dragged_id: &str,
    target_id: &str,
) -> Option<Option<String>> {
    let insert_after = should_insert_after(ordered_ids, dragged_id, target_id);
    compute_reorder_before(ordered_ids, dragged_id, target_id, insert_after)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reorder_before_computes_exact_rex_target() {
        let ids: Vec<String> = ["a", "b", "c", "d"].iter().map(|s| s.to_string()).collect();
        assert_eq!(compute_reorder_before(&ids, "a", "b", false), None);
        assert_eq!(compute_reorder_before(&ids, "a", "b", true), Some(Some("c".into())));
        assert_eq!(compute_reorder_before(&ids, "a", "d", true), Some(None));
        assert_eq!(compute_reorder_before(&ids, "d", "a", false), Some(Some("a".into())));
        assert_eq!(compute_reorder_before(&ids, "c", "b", true), None);

        // Smart directional reorder: dragging any item onto the last item moves it to the end (`None`)
        assert_eq!(compute_smart_reorder_before(&ids, "a", "d"), Some(None));
        assert_eq!(compute_smart_reorder_before(&ids, "c", "d"), Some(None));
        assert_eq!(compute_smart_reorder_before(&ids, "a", "b"), Some(Some("c".into())));
        assert_eq!(compute_smart_reorder_before(&ids, "d", "a"), Some(Some("a".into())));
        assert_eq!(compute_smart_reorder_before(&ids, "c", "b"), Some(Some("b".into())));
    }
}
