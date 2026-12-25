use super::*;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum SettingsTab {
    General,
    Appearance,
    Shortcuts,
    Hosts,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum AddHostPopupTab {
    Manual,
    Discover,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum PinnedSidebarPanel {
    Waiting,
    Git,
}

pub(super) struct ActivityItem {
    pub(super) host_id: String,
    pub(super) session_id: String,
    pub(super) window_id: String,
    pub(super) block_id: String,
    pub(super) host_label: String,
    pub(super) session_label: String,
    pub(super) tab_label: String,
    pub(super) title: String,
    pub(super) detail: String,
    pub(super) program: String,
    pub(super) state: String,
    /// Primary status priority: 5=blocked, 4=error, 3=working, 2=done, 1=idle-agent, 0=terminal
    pub(super) status_priority: u8,
    /// Secondary sort key: most recent activity timestamp (ms since epoch)
    pub(super) last_activity_ms: u64,
}

pub(super) struct GitWorktreeRow {
    pub(super) path: String,
    pub(super) dir_name: String,
    pub(super) branch: String,
    pub(super) is_main: bool,
    pub(super) is_active: bool,
    pub(super) session_id: String,
    pub(super) session_label: String,
    pub(super) tab_window_id: Option<String>,
    pub(super) tab_count: usize,
}

pub(super) struct GitRepoGroup {
    pub(super) host_id: String,
    pub(super) host_label: String,
    pub(super) default_session_id: Option<String>,
    pub(super) repo_root: String,
    pub(super) repo_name: String,
    pub(super) worktrees: Vec<GitWorktreeRow>,
}

#[derive(Clone)]
pub(super) struct ExitingSession {
    pub(super) host_id: String,
    pub(super) session_id: String,
    pub(super) label: String,
}

#[derive(Clone)]
pub(super) struct ExitingTab {
    pub(super) host_id: String,
    pub(super) session_id: String,
    pub(super) window_id: String,
    pub(super) title: String,
    pub(super) program: String,
}

#[derive(Clone, Debug)]
pub(super) struct PendingShortcutConflict {
    pub(super) target_action: AppAction,
    pub(super) replace_idx: Option<usize>,
    pub(super) shortcut: Shortcut,
    pub(super) conflicts: Vec<AppAction>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum FloatingDragMode {
    Move,
    ResizeE,
    ResizeW,
    ResizeS,
    ResizeSE,
    ResizeSW,
}

#[derive(Clone)]
pub(super) struct FloatingDragState {
    pub(super) host_id: String,
    pub(super) session_id: String,
    pub(super) window_id: String,
    pub(super) layer_id: String,
    pub(super) mode: FloatingDragMode,
    pub(super) start_mouse: Point<Pixels>,
    pub(super) start_bounds: [f64; 4],
    pub(super) live_bounds: [f64; 4],
    pub(super) dirty: bool,
}

#[derive(Clone)]
pub(super) struct SplitDragState {
    pub(super) host_id: String,
    pub(super) session_id: String,
    pub(super) window_id: String,
    pub(super) split_key: String,
    pub(super) direction: String,
    pub(super) before_block_id: String,
    pub(super) after_block_id: String,
    pub(super) is_horizontal: bool,
    pub(super) container_bounds: Bounds<Pixels>,
    pub(super) live_ratio: f64,
    pub(super) dirty: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PaneDropZone {
    Left,
    Right,
    Top,
    Bottom,
    Center,
}

pub(super) fn compute_pane_drop_zone(pos: Point<Pixels>, bounds: Bounds<Pixels>) -> PaneDropZone {
    let w = f32::from(bounds.size.width).max(1.0);
    let h = f32::from(bounds.size.height).max(1.0);
    let rx = ((f32::from(pos.x) - f32::from(bounds.origin.x)) / w).clamp(0.0, 1.0);
    let ry = ((f32::from(pos.y) - f32::from(bounds.origin.y)) / h).clamp(0.0, 1.0);
    if (0.26..=0.74).contains(&rx) && (0.26..=0.74).contains(&ry) {
        return PaneDropZone::Center;
    }
    let dl = rx;
    let dr = 1.0 - rx;
    let dt = ry;
    let db = 1.0 - ry;
    let min_d = dl.min(dr).min(dt).min(db);
    if (min_d - dl).abs() < f32::EPSILON {
        PaneDropZone::Left
    } else if (min_d - dr).abs() < f32::EPSILON {
        PaneDropZone::Right
    } else if (min_d - dt).abs() < f32::EPSILON {
        PaneDropZone::Top
    } else {
        PaneDropZone::Bottom
    }
}

pub(super) fn first_leaf_block_id(node: &LayoutNode) -> Option<String> {
    if let Some(ref bid) = node.block_id {
        return Some(bid.clone());
    }
    if let Some(ref split) = node.split {
        return first_leaf_block_id(&split.before).or_else(|| first_leaf_block_id(&split.after));
    }
    None
}

#[derive(Clone, Debug)]
pub(super) enum RenameTarget {
    Session { host_id: String, session_id: String },
    Window { host_id: String, session_id: String, window_id: String },
    Block { host_id: String, session_id: String, block_id: String },
}

#[derive(Clone, Debug)]
pub(super) enum ContextMenuKind {
    AppMenu,
    Session {
        host_id: String,
        session_id: String,
        current_label: String,
        git_repo: Option<(String, String)>,
    },
    Worktree {
        host_id: String,
        session_id: String,
        repo_root: String,
        repo_name: String,
        worktree_path: String,
        dir_name: String,
        branch: String,
        is_main: bool,
        tab_count: usize,
    },
    Tab {
        host_id: String,
        session_id: String,
        window_id: String,
        current_label: String,
        title: String,
        program: String,
    },
    Pane {
        host_id: String,
        session_id: String,
        window_id: String,
        block_id: String,
        current_label: String,
        is_floating: bool,
        can_float: bool,
        anchor_tiled_block_id: Option<String>,
    },
}

#[derive(Clone, Debug)]
pub(super) struct ContextMenuState {
    pub(super) position: Point<Pixels>,
    pub(super) kind: ContextMenuKind,
}

pub(super) struct RenameDialogState {
    pub(super) target: RenameTarget,
    pub(super) input: Entity<TextInputView>,
}

pub(super) struct TerminalSearchState {
    pub(super) host_id: String,
    pub(super) block_id: String,
    pub(super) query: String,
    pub(super) input: Entity<TextInputView>,
}

pub(super) enum WorktreeModalState {
    Create {
        host_id: String,
        session_id: String,
        repo_root: String,
        repo_name: String,
        branch_input: Entity<TextInputView>,
        path_input: Entity<TextInputView>,
        path_edited_manually: bool,
        open_in_new_tab: bool,
        submitting: bool,
        request_id: Option<u64>,
        error: Option<String>,
    },
    Delete {
        host_id: String,
        session_id: String,
        repo_root: String,
        worktree_path: String,
        dir_name: String,
        branch: String,
        tab_count: usize,
        force: bool,
        close_tabs: bool,
        submitting: bool,
        request_id: Option<u64>,
        error: Option<String>,
    },
}

/// One row in the multi-hop SSH Jump editor (hop host address + optional per-hop password).
pub(super) struct JumpHopRowState {
    pub(super) id: u64,
    pub(super) host: Entity<TextInputView>,
    pub(super) password: Entity<TextInputView>,
}

/// Live `TextInputView`-backed form state for Add Host and inline Edit Host.
pub(super) struct HostFormState {
    pub(super) label: Entity<TextInputView>,
    pub(super) address: Entity<TextInputView>,
    pub(super) backup_address: Entity<TextInputView>,
    pub(super) password: Entity<TextInputView>,
    pub(super) hops: Vec<JumpHopRowState>,
    pub(super) next_hop_id: u64,
}

#[derive(Clone, Debug)]
pub(super) struct PaneWorktreeHoverState {
    pub(super) host_id: String,
    pub(super) session_id: String,
    pub(super) block_id: String,
    pub(super) repo_root: String,
    pub(super) active_wt_norm: String,
    pub(super) anchor: Point<Pixels>,
    pub(super) over_trigger: bool,
    pub(super) over_menu: bool,
    pub(super) close_gen: u64,
}

#[derive(Clone, Debug)]
pub(super) struct SavedSelection {
    pub(super) host_id: String,
    pub(super) session_id: String,
    pub(super) window_id: Option<String>,
    pub(super) block_id: Option<String>,
}

/// Root 3-level Rex macOS-styled workspace:
///   Level 1 (Left Sidebar): Hosts & Sessions (pill rows, drag to reorder, animated collapse)
///   Level 2 (Top Right):    Modern rounded Horizontal Tabs (drag to reorder, drop panes onto tabs or "+")
///   Level 3 (Below Tabs):   Floating rounded-12 Split Pane cards (seamless titlebar sharing pane body bg!)

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PaneFocusDirection {
    Up,
    Down,
    Left,
    Right,
}

pub(super) const PHONE_PAGER_GAP: f32 = 12.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PhoneSwipeAxis {
    Horizontal,
    Vertical,
}

#[derive(Clone, Debug)]
pub(super) struct PhonePagerAnim {
    /// Outgoing or peeked companion pane `(window_id, block_id)` rendered beside the active pane.
    pub(super) outgoing_pane: Option<(String, String)>,
    /// `-1.0` = placed to the LEFT of the active pane, `+1.0` = placed to the RIGHT.
    pub(super) outgoing_side: f32,
    /// Initial pixel offset of the active pane (animates smoothly to `0.0`).
    pub(super) start_offset_x: f32,
    pub(super) started_at: std::time::Instant,
    pub(super) duration: std::time::Duration,
}

#[derive(Clone)]
pub(super) enum ImagePreviewStatus {
    Loading,
    Ready(crate::image_preview::DecodedImagePreview),
    Error(String),
}

#[derive(Clone)]
pub(super) struct ImagePreviewState {
    pub(super) request_id: u64,
    pub(super) host_label: String,
    pub(super) title: String,
    pub(super) source_label: String,
    pub(super) open_url: Option<String>,
    /// `None` = Fit to window, `Some(factor)` = explicit zoom multiplier (e.g. 1.0 = 100%).
    pub(super) zoom: Option<f32>,
    pub(super) status: ImagePreviewStatus,
}

#[derive(Clone, Debug)]
pub(super) struct ServerInstallGuideState {
    pub(super) host_id: String,
    pub(super) host_label: String,
    pub(super) host_url: String,
    pub(super) backend: HostBackend,
    pub(super) copied_key: Option<&'static str>,
    pub(super) install_task_id: Option<u64>,
    pub(super) install_start_error: Option<String>,
}

