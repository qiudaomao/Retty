use crate::config::{
    normalize_host_url_for_backend, normalize_jump_hops, split_inline_jump, AppAction, AppConfig,
    AppIconStyle, HostBackend, HostConfig, JumpHopConfig, Shortcut, WindowsShortcutPreset,
    WorkingIconEffect,
};
use crate::discovery::DiscoveredRemote;
use crate::herdr::client::local_herdr_available;
use crate::menu;
use crate::onboarding::{
    herdr_core_install_command, probe_local_daemons, rex_install_command, start_local_herdr_core,
    start_local_rex, LocalDaemonProbe,
};
use crate::rex::protocol::{status_rank, LayoutNode, SessionSummary, WindowView};
use crate::shells::{RemoteOs, ShellProfile};
use crate::state::host::{
    block_title, block_title_with_label, custom_block_label, custom_window_label, display_program,
    format_relative_time, now_epoch_ms, pretty_path, program_name, representative_block,
    split_block_title_parts, split_window_title_parts, window_title, Backend, BlockMeta,
    ConnStatus, HostCommand, HostSnapshot,
};
use crate::ui::drag::{
    compute_smart_reorder_before, should_insert_after, DragGhostView, DragHost, DragPane,
    DragSession, DragTab,
};
use crate::ui::glyphs::{
    app_icon_preview, program_accent_color, resolve_icon_status_kind, retty_dino_icon,
    rex_tinted_glyph, SessionIconCandidate,
};
use crate::ui::i18n::Lang;
use crate::ui::icons::{
    hover_tooltip, icon_alert, icon_arrow_down, icon_arrow_up, icon_chat, icon_check,
    icon_chevron_left, icon_chevron_right, icon_close, icon_command, icon_copy, icon_desktop_mode,
    icon_edit, icon_eye, icon_file_text, icon_filter, icon_float, icon_git_branch, icon_globe,
    icon_image, icon_laptop, icon_new_float, icon_paperclip, icon_phone_mode, icon_pin, icon_plus,
    icon_refresh, icon_search, icon_send_up, icon_settings, icon_sidebar, icon_split_down,
    icon_split_right, icon_stop, icon_sun, icon_terminal, icon_win_close, icon_win_maximize,
    icon_win_minimize, icon_wrench, icon_zoom,
};
use crate::ui::terminal_view::TerminalView;
use crate::ui::theme::{
    pane_corner_badge, program_badge, stacked_program_badges, vertical_session_badges, Theme,
};
use crate::updater::{
    check_latest_release, download_and_install, download_update_only, fetch_recent_releases,
    open_downloaded_file, reveal_in_file_manager, DownloadedUpdate, ReleaseHistoryEntry,
    ReleaseUpdate, UpdateCheckOutcome, UpdateInstallStage, UpdateStatus, CURRENT_VERSION,
};
use gpui::{
    canvas, div, ease_out_quint, point, prelude::*, px, relative, rgb, rgba, Animation,
    AnimationExt, AnyElement, Bounds, BoxShadow, ClipboardItem, Context, DragMoveEvent,
    ElementInputHandler, Entity, EntityInputHandler, FocusHandle, Focusable, FontWeight, Hsla,
    IntoElement, KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    PathBuilder, Pixels, Point, Render, ScrollDelta, ScrollEvent, ScrollHandle, ShapedLine,
    SharedString, TextRun, TouchPhase, UTF16Selection, Window, WindowAppearance, WindowControlArea,
};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

mod agent_chat;
mod effects;
mod helpers;
mod onboarding;
mod overlays;
mod panes;
mod popovers;
mod settings;
mod sidebar;
mod state;
mod tab_bar;
mod text_input;
mod types;

use agent_chat::{AgentChatPaneEvent, AgentChatPaneView};
use effects::*;
use helpers::*;
use panes::{cycle_window_pane, find_pane_in_direction};
use state::pick_rendered_window_block;
use tab_bar::render_windows_caption_controls;
use text_input::TextInputView;
use types::*;

pub struct WorkspaceView {
    backend: Arc<Backend>,
    config: AppConfig,
    theme: Theme,
    snapshots: Arc<Vec<HostSnapshot>>,

    selected_host_id: Option<String>,
    selected_session_id: Option<String>,
    selected_window_id: Option<String>,
    hovered_tab_id: Option<String>,
    focused_block_id: Option<String>,
    /// Per-session last selected tab `(host_id, session_id) -> window_id`.
    session_selected_window: HashMap<(String, String), String>,
    /// Per-tab last focused pane `(host_id, session_id, window_id) -> block_id`.
    window_focused_block: HashMap<(String, String, String), String>,

    sidebar_open: bool,
    sidebar_anim_gen: usize,
    sidebar_anim_until: Option<std::time::Instant>,
    pinned_sidebar_panel: Option<PinnedSidebarPanel>,
    sidebar_filter_hovered: bool,
    sidebar_filter_was_shown: bool,
    sidebar_filter_anim_gen: usize,
    sidebar_filter_query: String,
    sidebar_filter_input: Entity<TextInputView>,
    collapsed_hosts: HashSet<String>,
    collapsed_sessions: HashSet<(String, String)>,
    collapsing_hosts: HashSet<String>,
    host_expand_gen: HashMap<String, usize>,

    // Right-click context menu, Rename modal, Terminal Search bar, & Git Worktree modal
    context_menu: Option<ContextMenuState>,
    rename_dialog: Option<RenameDialogState>,
    terminal_search: Option<TerminalSearchState>,
    last_search_query: String,
    worktree_modal: Option<WorktreeModalState>,
    next_worktree_req_id: u64,

    // Top-bar Eye popover (all waiting/active agents across hosts)
    waiting_open: bool,
    waiting_query: String,
    // Top-bar Git Branch popover (all detected Git repos & worktrees across hosts)
    git_popover_open: bool,
    git_popover_query: String,
    // Collapsed-sidebar Session Switcher popover
    session_switcher_open: bool,
    session_switcher_query: String,
    // Hover dropdown anchored below a pane header's worktree badge
    hovered_pane_wt_menu: Option<PaneWorktreeHoverState>,
    pane_wt_hover_seq: u64,
    // Brief visual confirmation after copying a pane's current working directory
    copied_pane_path: Option<(String, String)>,
    copied_pane_path_gen: u64,

    // Top-bar ⌘ Action Menu (command palette with multi-shortcut editing & conflict prompt)
    action_menu_open: bool,
    action_query: String,
    action_selected_idx: usize,
    recording_shortcut: Option<(AppAction, Option<usize>)>,
    shortcut_conflict: Option<PendingShortcutConflict>,

    // Cached TerminalView & AgentChatPaneView entities per (host_id, block_id)
    terminals: HashMap<(String, String), Entity<TerminalView>>,
    agent_chats: HashMap<(String, String), Entity<AgentChatPaneView>>,
    agent_chat_panes: HashSet<(String, String)>,
    rendered_chat_keys: HashSet<(String, String)>,
    agent_chat_cache: Arc<retty_core::agent_chat::TranscriptTailCache>,
    terminal_agent_usage: HashMap<(String, String), retty_core::agent_chat::AgentUsageSummary>,
    terminal_usage_in_flight: HashSet<(String, String)>,
    terminal_usage_probing: HashSet<(String, String)>,
    terminal_usage_last_poll: HashMap<(String, String), std::time::Instant>,
    terminal_usage_was_working: HashMap<(String, String), bool>,
    terminal_usage_session: HashMap<
        (String, String),
        (
            String,
            String,
            retty_core::agent_chat::AgentKind,
            std::time::Instant,
        ),
    >,
    tab_scroll_handle: ScrollHandle,
    /// When true, the next render focuses the active TerminalView's focus_handle (unless an overlay is open).
    pending_terminal_focus: bool,
    was_overlay_open: bool,
    /// Pending auto-selection targets when the user creates a new session, tab, or split pane.
    pending_focus_new_session: Option<String>,
    pending_focus_new_window: Option<(String, String)>,
    pending_focus_new_block: Option<(String, String)>,
    /// Last active `(host, session, window, block)` loaded from config, restored once its host comes online.
    pending_restore: Option<SavedSelection>,

    // Transition tracking for session/tab/pane add, remove, zoom, and move animations
    seeded_hosts: HashSet<String>,
    known_sessions: HashSet<(String, String)>,
    entering_sessions: HashSet<(String, String)>,
    exiting_sessions: Vec<ExitingSession>,

    known_windows: HashSet<(String, String)>,
    entering_windows: HashSet<(String, String)>,
    exiting_tabs: Vec<ExitingTab>,

    known_blocks: HashMap<(String, String), String>, // (host_id, block_id) -> window_id
    entering_blocks: HashSet<(String, String)>,
    closing_blocks: HashSet<(String, String)>,
    moved_blocks: HashMap<(String, String), usize>,
    move_anim_seq: usize,

    last_zoomed: HashMap<(String, String), Option<String>>, // (host_id, window_id) -> zoomed_block_id
    zoom_anim_gen: usize,
    zoom_anim_until: Option<std::time::Instant>,
    // Phone-mode interactive horizontal pager (1:1 follow-finger trackpad swipe + 2-pane page slide)
    phone_pager_offset_x: f32,
    phone_pager_dragging: bool,
    phone_pager_axis_lock: Option<PhoneSwipeAxis>,
    phone_pager_pre_dx: f32,
    phone_pager_pre_dy: f32,
    phone_pager_velocity_x: f32,
    phone_pager_ignore_inertia: bool,
    phone_pager_last_scroll_at: Option<std::time::Instant>,
    phone_pager_last_wheel_step: Option<std::time::Instant>,
    phone_pager_anim: Option<PhonePagerAnim>,

    // Interactive floating pane drag (move / bottom-right resize) + split divider drag + 5-zone pane drop
    floating_drag: Option<FloatingDragState>,
    split_drag: Option<SplitDragState>,
    pane_drop_preview: Option<(String, PaneDropZone)>,
    workspace_body_bounds: Rc<Cell<Bounds<Pixels>>>,

    // Settings & About modal state (General / Appearance / Shortcuts / Hosts)
    system_dark: bool,
    about_open: bool,
    recent_updates_open: bool,
    recent_updates_loading: bool,
    recent_updates_error: Option<String>,
    recent_updates: Vec<ReleaseHistoryEntry>,
    settings_open: Option<SettingsTab>,
    language_dropdown_open: bool,
    shell_picker_open: bool,
    last_window_active: bool,
    window_visible: bool,
    applied_window_bg: gpui::WindowBackgroundAppearance,
    applied_window_blur: Option<u32>,
    window_save_task: Option<gpui::Task<()>>,
    anim_epoch: std::time::Instant,
    anim_clock_task: Option<gpui::Task<()>>,
    anim_clock_interval_ms: Option<u64>,
    image_preview: Option<ImagePreviewState>,
    add_host_popup: Option<AddHostPopupTab>,
    editing_host_id: Option<String>,
    host_form: Option<HostFormState>,
    add_host_backend: HostBackend,
    add_host_error: Option<String>,
    copied_host_error_id: Option<String>,
    pending_install_guide_hosts: HashSet<String>,
    server_install_guide: Option<ServerInstallGuideState>,
    update_status: UpdateStatus,
    last_available_update: Option<ReleaseUpdate>,
    update_proxy_input: Entity<TextInputView>,
    onboarding_grace_done: bool,
    local_probe: LocalDaemonProbe,
    onboarding_starting: Option<&'static str>,
    onboarding_copied: Option<&'static str>,
    onboarding_feedback: Option<(bool, String)>,
    modal_focus: FocusHandle,

    root_focus: FocusHandle,
}

impl WorkspaceView {
    pub fn new(
        backend: Arc<Backend>,
        config: AppConfig,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let system_dark = matches!(
            window.appearance(),
            WindowAppearance::Dark | WindowAppearance::VibrantDark
        );
        let theme = Theme::resolve(
            &config.appearance,
            &config.light_theme,
            &config.dark_theme,
            system_dark,
        );
        backend.set_terminal_theme(theme.terminal_spec());

        cx.observe_window_appearance(window, |this, window, cx| {
            let dark = matches!(
                window.appearance(),
                WindowAppearance::Dark | WindowAppearance::VibrantDark
            );
            if this.system_dark != dark {
                this.system_dark = dark;
                this.apply_resolved_theme(cx);
            }
        })
        .detach();

        // Keep keyboard input focus on the active terminal pane whenever the window
        // regains activation or finishes a titlebar drag/move/resize without an overlay open.
        cx.observe_window_activation(window, |this, window, cx| {
            let active = window.is_window_active();
            this.last_window_active = active;
            if active {
                this.mark_active_window_seen();
                if !this.has_blocking_overlay()
                    && !this.is_sidebar_filter_focused(window, cx)
                {
                    this.pending_terminal_focus = true;
                    this.focus_active_terminal_if_idle(window, cx);
                }
            }
            cx.notify();
        })
        .detach();

        cx.observe_window_bounds(window, |this, window, cx| {
            this.window_save_task = crate::window_state::schedule_save(window, cx);
            if window.is_window_active()
                && !this.has_blocking_overlay()
                && !this.is_sidebar_filter_focused(window, cx)
            {
                this.focus_active_terminal_if_idle(window, cx);
            }
        })
        .detach();

        // Whenever the currently focused pane leaves the rendered tree (e.g. tab/session switch,
        // pane close, or zoomed-pane toggle), immediately recover focus to the active terminal
        // (or `root_focus`) outside `DrawPhase` so `retty-root` shortcuts never go dead.
        cx.on_focus_lost(window, |this, window, cx| {
            if !window.is_window_active() || this.has_blocking_overlay() {
                return;
            }
            this.pending_terminal_focus = true;
            let weak = cx.entity().downgrade();
            window.defer(cx, move |window, cx| {
                let _ = weak.update(cx, |this, cx| {
                    this.focus_active_terminal_if_idle(window, cx);
                });
            });
        })
        .detach();

        // Pause all repeating & transition animations immediately when the window becomes
        // occluded behind another window, minimized, hidden, or on a sleeping display.
        let weak_vis = cx.entity().downgrade();
        window
            .observe_window_visibility(move |vis, _w, cx| {
                let visible = vis.is_visible();
                let _ = weak_vis.update(cx, |this, cx| {
                    if this.window_visible != visible {
                        this.window_visible = visible;
                        cx.notify();
                    }
                });
            })
            .detach();

        let snapshots = Arc::new(backend.snapshots());
        let sidebar_open = if config.phone_mode {
            false
        } else {
            config.sidebar_open
        };
        let pending_restore = match (config.last_host_id.clone(), config.last_session_id.clone()) {
            (Some(host_id), Some(session_id)) => Some(SavedSelection {
                host_id,
                session_id,
                window_id: config.last_window_id.clone(),
                block_id: config.last_block_id.clone(),
            }),
            _ => None,
        };
        let root_focus = cx.focus_handle();
        let modal_focus = cx.focus_handle();
        let initial_lang = Lang::resolve(&config.language);
        let filter_placeholder: SharedString = initial_lang
            .pick("Filter", "过滤")
            .into();
        let ws_filter_change = cx.entity().downgrade();
        let ws_filter_cancel = ws_filter_change.clone();
        let sidebar_filter_input = cx.new(|cx| {
            let mut inp = TextInputView::new_input(
                "sidebar-filter-input",
                String::new(),
                filter_placeholder,
                theme,
                false,
                cx,
            );
            inp.height = 24.0;
            inp.font_size = 11.5;
            inp.borderless = true;
            inp.on_change = Some(Box::new(move |val, _w, cx| {
                if let Some(ws) = ws_filter_change.upgrade() {
                    ws.update(cx, |this, cx| {
                        this.sidebar_filter_query = val;
                        cx.notify();
                    });
                }
            }));
            inp.on_cancel = Some(Box::new(move |w, cx| {
                if let Some(ws) = ws_filter_cancel.upgrade() {
                    ws.update(cx, |this, cx| {
                        this.sidebar_filter_query.clear();
                        this.sidebar_filter_input
                            .update(cx, |v, cx| v.set_text(String::new(), cx));
                        this.pending_terminal_focus = true;
                        this.focus_active_terminal_if_idle(w, cx);
                        cx.notify();
                    });
                }
            }));
            inp
        });

        let ws_proxy_change = cx.entity().downgrade();
        let ws_proxy_submit = ws_proxy_change.clone();
        let initial_proxy = config.update_proxy.clone().unwrap_or_default();
        let update_proxy_input = cx.new(|cx| {
            let mut inp = TextInputView::new_input(
                "update-proxy-input",
                initial_proxy,
                "http://127.0.0.1:7890",
                theme,
                false,
                cx,
            );
            inp.height = 28.0;
            inp.font_size = 11.5;
            inp.on_change = Some(Box::new(move |val, _w, cx| {
                if let Some(ws) = ws_proxy_change.upgrade() {
                    ws.update(cx, |this, cx| {
                        this.set_update_proxy(val, cx);
                    });
                }
            }));
            inp.on_submit = Some(Box::new(move |_val, _w, cx| {
                if let Some(ws) = ws_proxy_submit.upgrade() {
                    ws.update(cx, |this, cx| {
                        this.check_for_updates(false, cx);
                    });
                }
            }));
            inp
        });

        let agent_chat_panes: HashSet<(String, String)> = config
            .agent_chat_panes
            .iter()
            .filter_map(|raw| {
                let (h, b) = raw.split_once("::")?;
                if h.is_empty() || b.is_empty() {
                    None
                } else {
                    Some((h.to_string(), b.to_string()))
                }
            })
            .collect();
        let rx = backend.ui_notify_rx.clone();
        cx.spawn(async move |this, cx| {
            while rx.recv().await.is_ok() {
                while rx.try_recv().is_ok() {}
                let state = this.update(cx, |view, cx| {
                    view.refresh_from_backend(cx);
                    (view.last_window_active, view.window_visible)
                });
                let Ok((active, visible)) = state else {
                    break;
                };
                // Immediately process the first metadata event for zero-latency clicks, then
                // coalesce rapid back-to-back title/status storms from background agents.
                let min_gap = if !visible {
                    Duration::from_millis(250)
                } else if !active {
                    Duration::from_millis(120)
                } else {
                    Duration::from_millis(32)
                };
                cx.background_executor().timer(min_gap).await;
            }
        })
        .detach();

        // Dedicated per-terminal frame notification loop: repaints ONLY the currently visible
        // active-tab TerminalView(s) without cloning HostSnapshots or running refresh_from_backend.
        let term_rx = backend.term_dirty_rx.clone();
        cx.spawn(async move |this, cx| {
            let mut batch: Vec<(String, String)> = Vec::with_capacity(8);
            while let Ok(first) = term_rx.recv().await {
                batch.clear();
                batch.push(first);
                while let Ok(next) = term_rx.try_recv() {
                    if !batch.contains(&next) {
                        batch.push(next);
                    }
                }
                let state = this.update(cx, |view, cx| {
                    if !view.window_visible {
                        // Drain any OSC 52 writes while hidden so stale clipboard writes never fire later.
                        for (hid, bid) in &batch {
                            if let Some(term) = view.terminals.get(&(hid.clone(), bid.clone())) {
                                let _ = term.read(cx).state.take_clipboard_write();
                            }
                        }
                        return (view.last_window_active, false, false);
                    }
                    let mut notified_any = false;
                    for (hid, bid) in &batch {
                        if view.is_block_in_active_window(hid, bid) {
                            if let Some(term) = view.terminals.get(&(hid.clone(), bid.clone())).cloned() {
                                if let Some(clip) = term.read(cx).state.take_clipboard_write() {
                                    cx.write_to_clipboard(ClipboardItem::new_string(clip));
                                }
                                term.update(cx, |_, cx| cx.notify());
                                notified_any = true;
                            }
                        } else if let Some(term) = view.terminals.get(&(hid.clone(), bid.clone())) {
                            // Discard background-tab OSC 52 writes so inactive panes cannot hijack the clipboard.
                            let _ = term.read(cx).state.take_clipboard_write();
                        }
                    }
                    (view.last_window_active, true, notified_any)
                });
                let Ok((active, visible, notified_any)) = state else {
                    break;
                };
                if !visible {
                    cx.background_executor()
                        .timer(Duration::from_millis(200))
                        .await;
                } else if notified_any && !active {
                    // Visible unfocused window (e.g. secondary monitor): cap background terminal
                    // stream repaints to 10 FPS while keeping focused panes at full native FPS.
                    cx.background_executor()
                        .timer(Duration::from_millis(100))
                        .await;
                }
            }
        })
        .detach();

        let initial_window_bg =
            crate::desired_window_background(config.window_opacity, config.window_blur);
        let mut view = Self {
            backend,
            config,
            theme,
            snapshots,
            selected_host_id: None,
            selected_session_id: None,
            selected_window_id: None,
            hovered_tab_id: None,
            focused_block_id: None,
            session_selected_window: HashMap::new(),
            window_focused_block: HashMap::new(),
            sidebar_open,
            sidebar_anim_gen: 0,
            sidebar_anim_until: None,
            pinned_sidebar_panel: None,
            sidebar_filter_hovered: false,
            sidebar_filter_was_shown: false,
            sidebar_filter_anim_gen: 0,
            sidebar_filter_query: String::new(),
            sidebar_filter_input,
            collapsed_hosts: HashSet::new(),
            collapsed_sessions: HashSet::new(),
            collapsing_hosts: HashSet::new(),
            host_expand_gen: HashMap::new(),
            context_menu: None,
            rename_dialog: None,
            terminal_search: None,
            last_search_query: String::new(),
            worktree_modal: None,
            next_worktree_req_id: 1,
            waiting_open: false,
            waiting_query: String::new(),
            git_popover_open: false,
            git_popover_query: String::new(),
            session_switcher_open: false,
            session_switcher_query: String::new(),
            hovered_pane_wt_menu: None,
            pane_wt_hover_seq: 0,
            copied_pane_path: None,
            copied_pane_path_gen: 0,
            action_menu_open: false,
            action_query: String::new(),
            action_selected_idx: 0,
            recording_shortcut: None,
            shortcut_conflict: None,
            terminals: HashMap::new(),
            agent_chats: HashMap::new(),
            agent_chat_panes,
            rendered_chat_keys: HashSet::new(),
            agent_chat_cache: Arc::new(retty_core::agent_chat::TranscriptTailCache::default()),
            terminal_agent_usage: HashMap::new(),
            terminal_usage_in_flight: HashSet::new(),
            terminal_usage_probing: HashSet::new(),
            terminal_usage_last_poll: HashMap::new(),
            terminal_usage_was_working: HashMap::new(),
            terminal_usage_session: HashMap::new(),
            tab_scroll_handle: ScrollHandle::new(),
            pending_terminal_focus: true,
            was_overlay_open: false,
            pending_focus_new_session: None,
            pending_focus_new_window: None,
            pending_focus_new_block: None,
            pending_restore,
            seeded_hosts: HashSet::new(),
            known_sessions: HashSet::new(),
            entering_sessions: HashSet::new(),
            exiting_sessions: Vec::new(),
            known_windows: HashSet::new(),
            entering_windows: HashSet::new(),
            exiting_tabs: Vec::new(),
            known_blocks: HashMap::new(),
            entering_blocks: HashSet::new(),
            closing_blocks: HashSet::new(),
            moved_blocks: HashMap::new(),
            move_anim_seq: 0,
            last_zoomed: HashMap::new(),
            zoom_anim_gen: 0,
            zoom_anim_until: None,
            phone_pager_offset_x: 0.0,
            phone_pager_dragging: false,
            phone_pager_axis_lock: None,
            phone_pager_pre_dx: 0.0,
            phone_pager_pre_dy: 0.0,
            phone_pager_velocity_x: 0.0,
            phone_pager_ignore_inertia: false,
            phone_pager_last_scroll_at: None,
            phone_pager_last_wheel_step: None,
            phone_pager_anim: None,
            floating_drag: None,
            split_drag: None,
            pane_drop_preview: None,
            workspace_body_bounds: Rc::new(Cell::new(Bounds::default())),
            system_dark,
            about_open: false,
            recent_updates_open: false,
            recent_updates_loading: false,
            recent_updates_error: None,
            recent_updates: Vec::new(),
            settings_open: None,
            language_dropdown_open: false,
            shell_picker_open: false,
            last_window_active: window.is_window_active(),
            window_visible: window.is_visible(),
            applied_window_bg: initial_window_bg,
            applied_window_blur: None,
            window_save_task: None,
            anim_epoch: std::time::Instant::now(),
            anim_clock_task: None,
            anim_clock_interval_ms: None,
            image_preview: None,
            add_host_popup: None,
            editing_host_id: None,
            host_form: None,
            add_host_backend: HostBackend::Rex,
            add_host_error: None,
            copied_host_error_id: None,
            pending_install_guide_hosts: HashSet::new(),
            server_install_guide: None,
            update_status: UpdateStatus::Idle,
            last_available_update: None,
            update_proxy_input,
            onboarding_grace_done: false,
            local_probe: LocalDaemonProbe::default(),
            onboarding_starting: None,
            onboarding_copied: None,
            onboarding_feedback: None,
            modal_focus,
            root_focus,
        };
        view.try_restore_last_selection(cx);
        view.ensure_valid_selection();
        // Initial non-blocking probe of local Rex / herdr-core binaries + brief grace timer
        // so returning users never see a flash of the onboarding card while hosts connect.
        view.refresh_local_probe(false, cx);
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(1600))
                .await;
            let _ = this.update(cx, |v, cx| {
                v.onboarding_grace_done = true;
                cx.notify();
            });
            // While no host is online, gently re-check every 3s so starting a local server
            // in an external terminal seamlessly brings Retty online without restarting.
            loop {
                cx.background_executor().timer(Duration::from_secs(3)).await;
                let probe = cx
                    .background_executor()
                    .spawn(async move { (probe_local_daemons(), local_herdr_available()) })
                    .await;
                let keep_polling = this
                    .update(cx, |v, cx| {
                        let any_online = v
                            .snapshots
                            .iter()
                            .any(|h| matches!(h.status, ConnStatus::Online));
                        if any_online {
                            return false;
                        }
                        let (next_probe, hc_running) = probe;
                        if v.local_probe != next_probe {
                            v.local_probe = next_probe;
                            cx.notify();
                        }
                        if hc_running
                            && !v
                                .snapshots
                                .iter()
                                .any(|h| h.config.is_local_herdr_core())
                        {
                            v.backend.send(HostCommand::AddHost {
                                config: HostConfig::local_herdr_core(),
                            });
                        }
                        for h in v.snapshots.iter() {
                            if matches!(h.status, ConnStatus::Offline) {
                                v.backend.send(HostCommand::Reconnect {
                                    host_id: h.config.id.clone(),
                                });
                            }
                        }
                        true
                    })
                    .unwrap_or(false);
                if !keep_polling {
                    break;
                }
            }
        })
        .detach();
        if view.config.auto_check_updates {
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(Duration::from_secs(4)).await;
                let _ = this.update(cx, |v, cx| v.check_for_updates(true, cx));
            })
            .detach();
        }
        view
    }
}

impl WorkspaceView {
    pub(super) fn trigger_zoom_anim(&mut self) {
        self.zoom_anim_gen = self.zoom_anim_gen.wrapping_add(1);
        self.zoom_anim_until = Some(std::time::Instant::now() + Duration::from_millis(240));
    }

    pub(super) fn trigger_sidebar_anim(&mut self) {
        self.sidebar_anim_gen = self.sidebar_anim_gen.wrapping_add(1);
        self.sidebar_anim_until = Some(std::time::Instant::now() + Duration::from_millis(230));
    }

    pub(super) fn has_modal_covering_workspace(&self) -> bool {
        self.settings_open.is_some()
            || self.about_open
            || self.recent_updates_open
            || self.worktree_modal.is_some()
            || self.image_preview.is_some()
            || self.server_install_guide.is_some()
    }

    pub(super) fn should_animate(&self, window: &Window) -> bool {
        window.is_window_active() && window.is_visible() && !self.has_modal_covering_workspace()
    }

    pub(super) fn anim_phase(&self, duration_ms: u64) -> f32 {
        let ms = self.anim_epoch.elapsed().as_millis() as u64;
        ((ms % duration_ms) as f32) / (duration_ms as f32)
    }

    /// Desired shared animation tick interval in ms when at least one visible sidebar session,
    /// tab, or active pane has a live working animation, or `None` when completely idle.
    fn working_anim_interval_ms(&self, window: &Window) -> Option<u64> {
        if !self.should_animate(window) {
            return None;
        }
        let mut any_dot_working = false;
        let mut active_pane_working = false;
        let mut active_has_chat = false;

        let sidebar_visible = self.sidebar_open && self.pinned_sidebar_panel.is_none();
        if sidebar_visible {
            for h in self.snapshots.iter() {
                if h.status != ConnStatus::Online || self.collapsed_hosts.contains(&h.config.id) {
                    continue;
                }
                if h.blocks
                    .values()
                    .any(|b| b.top_status().is_some_and(|s| s.state == "working"))
                {
                    any_dot_working = true;
                    break;
                }
            }
        }
        if let (Some(hid), Some(sid)) = (
            self.selected_host_id.as_deref(),
            self.selected_session_id.as_deref(),
        ) {
            if let Some(h) = self.snapshots.iter().find(|h| h.config.id == hid) {
                if let Some(v) = h.views.get(sid) {
                    let active_win = self
                        .selected_window_id
                        .as_deref()
                        .and_then(|wid| v.windows.iter().find(|w| w.window_id == wid))
                        .or_else(|| v.windows.first());
                    if let Some(aw) = active_win {
                        if let Some(zoomed) = aw.zoomed_block_id.as_deref() {
                            if h.blocks
                                .get(zoomed)
                                .and_then(|b| b.top_status())
                                .is_some_and(|s| s.state == "working")
                            {
                                active_pane_working = true;
                            }
                            if self.is_agent_chat_active(hid, zoomed) {
                                active_has_chat = true;
                            }
                        } else {
                            for blk in aw.terminal_blocks() {
                                if h.blocks
                                    .get(&blk.block_id)
                                    .and_then(|b| b.top_status())
                                    .is_some_and(|s| s.state == "working")
                                {
                                    active_pane_working = true;
                                }
                                if self.is_agent_chat_active(hid, &blk.block_id) {
                                    active_has_chat = true;
                                }
                            }
                        }
                    }
                    if !any_dot_working {
                        for w in &v.windows {
                            if w.terminal_blocks().iter().any(|blk| {
                                h.blocks
                                    .get(&blk.block_id)
                                    .and_then(|b| b.top_status())
                                    .is_some_and(|s| s.state == "working")
                            }) {
                                any_dot_working = true;
                                break;
                            }
                        }
                    }
                }
            }
        }

        if !active_pane_working && !any_dot_working {
            return None;
        }
        if active_has_chat {
            Some(160)
        } else if active_pane_working && self.config.working_icon_effect != WorkingIconEffect::Off {
            Some(100)
        } else {
            Some(200)
        }
    }

    fn is_block_in_active_window(&self, host_id: &str, block_id: &str) -> bool {
        if self.selected_host_id.as_deref() != Some(host_id) {
            return false;
        }
        let Some(sid) = self.selected_session_id.as_deref() else {
            return false;
        };
        let Some(host) = self.snapshots.iter().find(|h| h.config.id == host_id) else {
            return false;
        };
        let Some(view) = host.views.get(sid) else {
            return false;
        };
        let active_win = self
            .selected_window_id
            .as_deref()
            .and_then(|wid| view.windows.iter().find(|w| w.window_id == wid))
            .or_else(|| view.windows.first());
        active_win.is_some_and(|w| {
            if let Some(zoomed) = w.zoomed_block_id.as_deref() {
                zoomed == block_id
            } else {
                w.layers
                    .iter()
                    .flat_map(|l| &l.blocks)
                    .any(|b| b.is_terminal() && b.block_id == block_id)
            }
        })
    }

    fn sync_working_anim_clock(&mut self, interval_ms: Option<u64>, cx: &mut Context<Self>) {
        let Some(ms) = interval_ms else {
            self.anim_clock_task = None;
            self.anim_clock_interval_ms = None;
            return;
        };
        if self.anim_clock_task.is_some() && self.anim_clock_interval_ms == Some(ms) {
            return;
        }
        self.anim_clock_interval_ms = Some(ms);
        self.anim_clock_task = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(ms))
                    .await;
                let keep_going = this
                    .update(cx, |ws, cx| {
                        if !ws.last_window_active
                            || !ws.window_visible
                            || ws.has_modal_covering_workspace()
                        {
                            ws.anim_clock_task = None;
                            ws.anim_clock_interval_ms = None;
                            return false;
                        }
                        cx.notify();
                        true
                    })
                    .unwrap_or(false);
                if !keep_going {
                    break;
                }
            }
        }));
    }

    fn has_blocking_overlay(&self) -> bool {
        self.settings_open.is_some()
            || self.about_open
            || self.recent_updates_open
            || self.add_host_popup.is_some()
            || self.action_menu_open
            || self.waiting_open
            || self.git_popover_open
            || self.session_switcher_open
            || self.shell_picker_open
            || self.context_menu.is_some()
            || self.rename_dialog.is_some()
            || self.worktree_modal.is_some()
            || self.image_preview.is_some()
            || self.server_install_guide.is_some()
            || self.terminal_search.is_some()
    }

    fn is_sidebar_filter_focused(&self, window: &Window, cx: &Context<Self>) -> bool {
        self.sidebar_filter_input.read(cx).focus_handle.is_focused(window)
    }

    fn mark_active_window_seen(&self) {
        let (Some(hid), Some(sid)) = (
            self.selected_host_id.as_deref(),
            self.selected_session_id.as_deref(),
        ) else {
            return;
        };
        let Some(host) = self.snapshots.iter().find(|h| h.config.id == hid) else {
            return;
        };
        let Some(view) = host.views.get(sid) else {
            return;
        };
        let active_wid = self
            .selected_window_id
            .as_deref()
            .or(view.active_window_id.as_deref());
        let active_win = active_wid
            .and_then(|wid| view.windows.iter().find(|w| w.window_id == wid))
            .or_else(|| view.windows.first());
        if let Some(win) = active_win {
            for blk in win.terminal_blocks() {
                self.backend.mark_seen(hid, &blk.block_id);
            }
        }
    }

    pub(super) fn focus_active_terminal_if_idle(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.has_blocking_overlay() {
            return;
        }
        if !self.pending_terminal_focus && self.is_sidebar_filter_focused(window, cx) {
            return;
        }
        if !self.pending_terminal_focus {
            // If the user explicitly clicked into another split pane's Chat composer or transcript,
            // respect that focus and sync `focused_block_id` instead of snapping focus back.
            let active_chat_key = self.agent_chats.iter().find_map(|(k, chat)| {
                let c = chat.read(cx);
                let comp_h = c.composer_focus_handle(cx);
                if comp_h.is_focused(window) || c.chat_focus_handle.is_focused(window) {
                    Some(k.clone())
                } else {
                    None
                }
            });
            if let Some((chat_hid, chat_bid)) = active_chat_key {
                if self.selected_host_id.as_deref() != Some(chat_hid.as_str())
                    || self.focused_block_id.as_deref() != Some(chat_bid.as_str())
                {
                    self.selected_host_id = Some(chat_hid.clone());
                    self.focused_block_id = Some(chat_bid.clone());
                    if let (Some(sid), Some(wid)) = (
                        self.selected_session_id.clone(),
                        self.selected_window_id.clone(),
                    ) {
                        self.window_focused_block
                            .insert((chat_hid, sid, wid), chat_bid);
                    }
                    self.record_selection_memory();
                }
                return;
            }
        }
        if let (Some(hid), Some(bid)) = (
            self.selected_host_id.as_deref(),
            self.focused_block_id.as_deref(),
        ) {
            let key = (hid.to_string(), bid.to_string());
            if self.agent_chat_panes.contains(&key) {
                if let Some(chat) = self.agent_chats.get(&key).cloned() {
                    let composer_handle = chat.read(cx).composer_focus_handle(cx);
                    let chat_handle = chat.read(cx).chat_focus_handle.clone();
                    if self.pending_terminal_focus
                        || (!composer_handle.is_focused(window) && !chat_handle.is_focused(window))
                    {
                        window.focus(&composer_handle, cx);
                    }
                    self.pending_terminal_focus = false;
                    return;
                }
            }
            if let Some(term) = self.terminals.get(&key).cloned() {
                let handle = term.read(cx).focus_handle.clone();
                if self.pending_terminal_focus || !handle.is_focused(window) {
                    window.focus(&handle, cx);
                }
                self.pending_terminal_focus = false;
                return;
            }
            // The target pane has not been created by `render()` yet (e.g. first visit to a tab).
            // Move focus off the about-to-be-unmounted previous pane onto `self.root_focus` so
            // global shortcuts stay reachable while preserving `pending_terminal_focus` for render.
            if !self.root_focus.is_focused(window) {
                window.focus(&self.root_focus, cx);
            }
            return;
        }
        // Empty tab or no active pane: keep focus on `retty-root` so global shortcuts never drop
        // out of GPUI's focus dispatch path.
        if !self.root_focus.contains_focused(window, cx) {
            window.focus(&self.root_focus, cx);
        }
        self.pending_terminal_focus = false;
    }

    /// Focus the active terminal immediately (outside `DrawPhase`) and schedule a post-render
    /// verification pass so newly mounted tabs/panes always become focused and register their
    /// `EntityInputHandler` + `FocusHandle` in `rendered_frame.dispatch_tree`.
    pub(super) fn focus_active_terminal_after_switch(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.pending_terminal_focus = true;
        self.focus_active_terminal_if_idle(window, cx);
        let weak = cx.entity().downgrade();
        window.defer(cx, move |window, cx| {
            let _ = weak.update(cx, |this, cx| {
                this.focus_active_terminal_if_idle(window, cx);
            });
            let weak_post = weak.clone();
            // Frame N renders and mounts the newly selected tab's TerminalView; run a follow-up
            // check on Frame N+1 (outside DrawPhase) so `window.focus` + `window.refresh` always
            // commit the new terminal's FocusHandle and IME InputHandler into `rendered_frame`.
            window.on_next_frame(move |window, _cx| {
                window.on_next_frame(move |window, cx| {
                    let _ = weak_post.update(cx, |this, cx| {
                        this.focus_active_terminal_if_idle(window, cx);
                        if let Some(focused) = window.focused(cx) {
                            if !focused.is_rendered(window) {
                                window.refresh();
                            }
                        }
                    });
                });
            });
        });
    }

    /// Non-interactive titlebar drag spacer: uses `WindowControlArea::Drag` for macOS/Windows
    /// native hit-testing and explicitly triggers `window.start_window_move()` (plus double-click
    /// maximize) on Linux Wayland/X11 where `on_hit_test_window_control` is a no-op, while keeping
    /// keyboard focus on the active terminal pane.
    fn window_drag_spacer(&self, cx: &mut Context<Self>) -> gpui::Div {
        let d = div()
            .flex_1()
            .h_full()
            .window_control_area(WindowControlArea::Drag);
        #[cfg(target_os = "linux")]
        {
            d.on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, ev: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    this.pending_terminal_focus = true;
                    if ev.click_count >= 2 {
                        window.zoom_window();
                    } else {
                        window.start_window_move();
                    }
                    this.focus_active_terminal_if_idle(window, cx);
                }),
            )
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = cx;
            d
        }
    }

    /// Transparent edge and corner resize hit zones for Linux Client-Side Decorations (CSD),
    /// required on GNOME Wayland where Mutter does not support server-side decorations.
    #[cfg(target_os = "linux")]
    fn render_linux_csd_resize_handles(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let edge_thickness = px(5.0);
        let corner_size = px(10.0);

        let make_handle =
            |edge: gpui::ResizeEdge, el: gpui::Stateful<gpui::Div>, cx: &mut Context<Self>| -> AnyElement {
                let el = match edge {
                    gpui::ResizeEdge::Top | gpui::ResizeEdge::Bottom => el.cursor_ns_resize(),
                    gpui::ResizeEdge::Left | gpui::ResizeEdge::Right => el.cursor_ew_resize(),
                    gpui::ResizeEdge::TopLeft | gpui::ResizeEdge::BottomRight => el.cursor_nwse_resize(),
                    gpui::ResizeEdge::TopRight | gpui::ResizeEdge::BottomLeft => el.cursor_nesw_resize(),
                };
                el.on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |_this, _ev: &MouseDownEvent, window, cx| {
                        cx.stop_propagation();
                        window.start_window_resize(edge);
                    }),
                )
                .into_any_element()
            };

        vec![
            make_handle(
                gpui::ResizeEdge::Top,
                div()
                    .id("linux-csd-resize-top")
                    .absolute()
                    .top_0()
                    .left(corner_size)
                    .right(corner_size)
                    .h(edge_thickness),
                cx,
            ),
            make_handle(
                gpui::ResizeEdge::Bottom,
                div()
                    .id("linux-csd-resize-bottom")
                    .absolute()
                    .bottom_0()
                    .left(corner_size)
                    .right(corner_size)
                    .h(edge_thickness),
                cx,
            ),
            make_handle(
                gpui::ResizeEdge::Left,
                div()
                    .id("linux-csd-resize-left")
                    .absolute()
                    .left_0()
                    .top(corner_size)
                    .bottom(corner_size)
                    .w(edge_thickness),
                cx,
            ),
            make_handle(
                gpui::ResizeEdge::Right,
                div()
                    .id("linux-csd-resize-right")
                    .absolute()
                    .right_0()
                    .top(corner_size)
                    .bottom(corner_size)
                    .w(edge_thickness),
                cx,
            ),
            make_handle(
                gpui::ResizeEdge::TopLeft,
                div()
                    .id("linux-csd-resize-top-left")
                    .absolute()
                    .top_0()
                    .left_0()
                    .w(corner_size)
                    .h(corner_size),
                cx,
            ),
            make_handle(
                gpui::ResizeEdge::TopRight,
                div()
                    .id("linux-csd-resize-top-right")
                    .absolute()
                    .top_0()
                    .right_0()
                    .w(corner_size)
                    .h(corner_size),
                cx,
            ),
            make_handle(
                gpui::ResizeEdge::BottomLeft,
                div()
                    .id("linux-csd-resize-bottom-left")
                    .absolute()
                    .bottom_0()
                    .left_0()
                    .w(corner_size)
                    .h(corner_size),
                cx,
            ),
            make_handle(
                gpui::ResizeEdge::BottomRight,
                div()
                    .id("linux-csd-resize-bottom-right")
                    .absolute()
                    .bottom_0()
                    .right_0()
                    .w(corner_size)
                    .h(corner_size),
                cx,
            ),
        ]
    }
}

impl Focusable for WorkspaceView {
    fn focus_handle(&self, _cx: &gpui::App) -> FocusHandle {
        self.root_focus.clone()
    }
}

impl Render for WorkspaceView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        crate::ui::glyphs::set_render_scale_factor(window.scale_factor());
        self.last_window_active = window.is_window_active();
        self.window_visible = window.is_visible();
        let anim_interval_ms = self.working_anim_interval_ms(window);
        self.sync_working_anim_clock(anim_interval_ms, cx);
        let t = self.theme;
        let lang = self.lang();
        let is_windows = cfg!(target_os = "windows")
            || (cfg!(target_os = "linux")
                && matches!(window.window_decorations(), gpui::Decorations::Client { .. }));
        let is_maximized = window.is_maximized();
        let is_fullscreen = window.is_fullscreen();
        let active_host = self
            .selected_host_id
            .as_deref()
            .and_then(|hid| self.snapshots.iter().find(|h| h.config.id == hid))
            .cloned();
        let active_session = active_host.as_ref().and_then(|h| {
            self.selected_session_id
                .as_deref()
                .and_then(|sid| h.sessions.iter().find(|s| s.session_id == sid))
                .cloned()
        });

        self.rendered_chat_keys.clear();
        let right_pane: AnyElement = if let (Some(host), Some(session)) = (active_host, active_session) {
            let view = host.views.get(&session.session_id).cloned();
            let windows = view.as_ref().map(|v| v.windows.clone()).unwrap_or_default();
            let active_win = self
                .selected_window_id
                .as_deref()
                .and_then(|wid| windows.iter().find(|w| w.window_id == wid))
                .or_else(|| windows.first())
                .cloned();

            let phone_mode = self.config.phone_mode;
            let show_top_bar = phone_mode || !self.config.vertical_tabs || !self.sidebar_open || is_windows;
            let tab_bar = show_top_bar
                .then(|| self.render_tab_bar(&host, &session, &windows, window, cx));

            let body_bounds_cell = self.workspace_body_bounds.clone();
            let body: AnyElement = if phone_mode {
                let ordered = Self::ordered_session_panes(&host, &windows);
                let target_pair: Option<(WindowView, String)> = active_win
                    .as_ref()
                    .and_then(|win| {
                        let bid = self
                            .focused_block_id
                            .as_deref()
                            .filter(|b| {
                                win.terminal_blocks().iter().any(|tb| tb.block_id == *b)
                            })
                            .map(String::from)
                            .or_else(|| pick_rendered_window_block(win, &host.blocks, None));
                        bid.map(|b| (win.clone(), b))
                    })
                    .or_else(|| {
                        windows.first().and_then(|win| {
                            pick_rendered_window_block(win, &host.blocks, None)
                                .map(|b| (win.clone(), b))
                        })
                    });

                // Advance or finish any active page-settle / click-slide animation at native vsync.
                if let Some(ref anim) = self.phone_pager_anim {
                    if anim.started_at.elapsed() >= anim.duration || !self.should_animate(window) {
                        self.phone_pager_anim = None;
                    } else {
                        window.request_animation_frame();
                    }
                }

                let (pager_offset_x, anim_outgoing, anim_side) = self.current_phone_pager_offset();
                let is_sliding = self.phone_pager_dragging || self.phone_pager_anim.is_some();

                let stage_el: AnyElement = if let Some((win, bid)) = target_pair {
                    let active_el = self
                        .render_single_pane(&host, &session.session_id, &win, &bid, None, 1, cx)
                        .into_any_element();

                    if is_sliding && pager_offset_x.abs() > 0.25 {
                        let vp_w = self.phone_pager_viewport_width();
                        let stride = vp_w + PHONE_PAGER_GAP;

                        let companion_spec: Option<((String, String), f32)> = if self.phone_pager_dragging {
                            let cur_idx = ordered
                                .iter()
                                .position(|(w, b)| *w == win.window_id && *b == bid)
                                .or_else(|| ordered.iter().position(|(_, b)| *b == bid));
                            if let Some(ci) = cur_idx {
                                if pager_offset_x < -0.5 {
                                    ordered.get(ci + 1).cloned().map(|p| (p, 1.0))
                                } else if pager_offset_x > 0.5 && ci > 0 {
                                    ordered.get(ci - 1).cloned().map(|p| (p, -1.0))
                                } else {
                                    None
                                }
                            } else {
                                None
                            }
                        } else {
                            anim_outgoing.map(|p| (p, anim_side))
                        };

                        let companion_el: Option<(AnyElement, f32)> =
                            companion_spec.and_then(|((c_wid, c_bid), side)| {
                                if c_wid == win.window_id && c_bid == bid {
                                    return None;
                                }
                                let c_win = windows.iter().find(|w| w.window_id == c_wid)?.clone();
                                let el = self
                                    .render_single_pane(
                                        &host,
                                        &session.session_id,
                                        &c_win,
                                        &c_bid,
                                        None,
                                        1,
                                        cx,
                                    )
                                    .into_any_element();
                                Some((el, pager_offset_x + side * stride))
                            });

                        div()
                            .relative()
                            .size_full()
                            .overflow_hidden()
                            .when_some(companion_el, |stage, (c_el, c_x)| {
                                stage.child(
                                    div()
                                        .absolute()
                                        .top_0()
                                        .bottom_0()
                                        .left(px(c_x))
                                        .w(px(vp_w))
                                        .child(c_el),
                                )
                            })
                            .child(
                                div()
                                    .absolute()
                                    .top_0()
                                    .bottom_0()
                                    .left(px(pager_offset_x))
                                    .w(px(vp_w))
                                    .child(active_el),
                            )
                            .into_any_element()
                    } else {
                        active_el
                    }
                } else {
                    div()
                        .size_full()
                        .rounded(px(PANE_CORNER_RADIUS))
                        .bg(rgb(t.pane_bg))
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(13.0))
                        .text_color(rgb(t.text_dim))
                        .child(lang.pick(
                            "No tabs in this session — press + or ⌘T",
                            "当前会话暂无标签页 — 点击 + 或按 ⌘T 新建",
                        ))
                        .into_any_element()
                };

                div()
                    .id("phone-mode-pane-viewport")
                    .relative()
                    .size_full()
                    .overflow_hidden()
                    .on_scroll(cx.listener(|this, ev: &ScrollEvent, _, cx| {
                        if this.handle_phone_mode_scroll(ev, cx) {
                            cx.stop_propagation();
                        }
                    }))
                    .child(
                        canvas(
                            move |bounds, _, _| {
                                body_bounds_cell.set(bounds);
                            },
                            |_, _, _, _| {},
                        )
                        .absolute()
                        .inset_0()
                        .size_full(),
                    )
                    .child(stage_el)
                    .into_any_element()
            } else if let Some(win) = active_win {
                let pane_count = win.terminal_blocks().len();
                let floating_layers = win.floating_layers();
                let has_floating = !floating_layers.is_empty();

                if let Some(zoomed) = win.zoomed_block_id.as_deref() {
                    self.render_single_pane(&host, &session.session_id, &win, zoomed, None, pane_count, cx)
                        .into_any_element()
                } else {
                    let tiled_el: AnyElement = if let Some(layout) = win.tiled_layout() {
                        self.render_pane_tree(&host, &session.session_id, &win, layout, None, pane_count, cx)
                    } else if has_floating {
                        // All panes in this tab are currently floating — keep a clean subtle backdrop.
                        div()
                            .size_full()
                            .rounded(px(PANE_CORNER_RADIUS))
                            .border_1()
                            .border_color(rgb(t.border_subtle))
                            .into_any_element()
                    } else if let Some(bid) = representative_block(&win, &host.blocks) {
                        self.render_single_pane(&host, &session.session_id, &win, &bid, None, pane_count, cx)
                            .into_any_element()
                    } else {
                        div()
                            .size_full()
                            .rounded(px(PANE_CORNER_RADIUS))
                            .bg(rgb(t.pane_bg))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(13.0))
                            .text_color(rgb(t.text_dim))
                            .child(lang.pick("Empty tab", "空标签页"))
                            .into_any_element()
                    };

                    let mut floating_els: Vec<AnyElement> = Vec::with_capacity(floating_layers.len());
                    for (idx, layer) in floating_layers.iter().enumerate() {
                        let lid = layer
                            .layer_id
                            .clone()
                            .unwrap_or_else(|| format!("float-{idx}"));
                        let bounds = self
                            .floating_drag
                            .as_ref()
                            .filter(|d| {
                                d.host_id == host.config.id
                                    && d.session_id == session.session_id
                                    && d.layer_id == lid
                            })
                            .map(|d| d.live_bounds)
                            .unwrap_or_else(|| layer.normalized_bounds());

                        let layer_content: Option<AnyElement> = if let Some(ref layout) = layer.layout {
                            Some(self.render_pane_tree(
                                &host,
                                &session.session_id,
                                &win,
                                layout,
                                Some((&lid, bounds)),
                                pane_count,
                                cx,
                            ))
                        } else {
                            layer.blocks.first().map(|b| {
                                self.render_single_pane(
                                    &host,
                                    &session.session_id,
                                    &win,
                                    &b.block_id,
                                    Some((&lid, bounds)),
                                    pane_count,
                                    cx,
                                )
                                .into_any_element()
                            })
                        };

                        if let Some(content) = layer_content {
                            floating_els.push(
                                div()
                                    .id(SharedString::from(format!("float-layer-{lid}")))
                                    .absolute()
                                    .left(relative(bounds[0] as f32))
                                    .top(relative(bounds[1] as f32))
                                    .w(relative(bounds[2] as f32))
                                    .h(relative(bounds[3] as f32))
                                    .occlude()
                                    .on_scroll(|_, _, cx| cx.stop_propagation())
                                    .child(content)
                                    .into_any_element(),
                            );
                        }
                    }

                    div()
                        .relative()
                        .size_full()
                        .child(
                            canvas(
                                move |bounds, _, _| {
                                    body_bounds_cell.set(bounds);
                                },
                                |_, _, _, _| {},
                            )
                            .absolute()
                            .inset_0()
                            .size_full(),
                        )
                        .child(tiled_el)
                        .children(floating_els)
                        .into_any_element()
                }
            } else {
                div()
                    .size_full()
                    .rounded(px(PANE_CORNER_RADIUS))
                    .bg(rgb(t.pane_bg))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(13.0))
                    .text_color(rgb(t.text_dim))
                    .child(lang.pick("No tabs in this session — press + or ⌘T", "当前会话暂无标签页 — 点击 + 或按 ⌘T 新建"))
                    .into_any_element()
            };

            let zoom_gen = self.zoom_anim_gen;
            let zoom_anim_active = match self.zoom_anim_until {
                Some(until) if std::time::Instant::now() < until => {
                    zoom_gen > 0 && self.should_animate(window)
                }
                Some(_) => {
                    self.zoom_anim_until = None;
                    false
                }
                None => false,
            };
            let animated_body: AnyElement = if zoom_anim_active {
                div()
                    .size_full()
                    .child(body)
                    .with_animation(
                        SharedString::from(format!("pane-zoom-{zoom_gen}")),
                        Animation::new(Duration::from_millis(190)).with_easing(ease_out_quint()),
                        |el, d| el.p(px(12.0 * (1.0 - d))).opacity(0.65 + 0.35 * d),
                    )
                    .into_any_element()
            } else {
                body
            };

            let phone_bottom_bar = phone_mode
                .then(|| self.render_phone_layout_bar(&host, &session, &windows, cx));

            div()
                .flex_1()
                .h_full()
                .flex()
                .flex_col()
                .overflow_hidden()
                .when_some(tab_bar, |el, bar| el.child(bar))
                .when(!show_top_bar, |el| {
                    // Slim top drag region when the horizontal tab bar is hidden in Vertical Tabs mode
                    el.child(
                        div()
                            .h(px(if cfg!(target_os = "macos") { 8.0 } else { 5.0 }))
                            .w_full()
                            .flex_shrink_0()
                            .child(self.window_drag_spacer(cx)),
                    )
                })
                .child(
                    div()
                        .flex_1()
                        .w_full()
                        .px(px(if cfg!(target_os = "macos") { 8.0 } else { 5.0 }))
                        .pb(px(if phone_mode {
                            4.0
                        } else if cfg!(target_os = "macos") {
                            8.0
                        } else {
                            5.0
                        }))
                        .pt(px(0.0))
                        .child(animated_body),
                )
                .when_some(phone_bottom_bar, |el, bar| el.child(bar))
                .into_any_element()
        } else {
            let phone_mode = self.config.phone_mode;
            let show_empty_top_bar = phone_mode || is_windows || !self.sidebar_open;
            let need_empty_traffic_pad =
                !self.sidebar_open && cfg!(target_os = "macos") && !is_fullscreen;
            let sc_sidebar = self.shortcut_hint(AppAction::ToggleSidebar);
            div()
                .flex_1()
                .h_full()
                .flex()
                .flex_col()
                .when(show_empty_top_bar, |el| {
                    el.child(
                        div()
                            .h(px(TOP_BAR_HEIGHT))
                            .w_full()
                            .pl(px(if need_empty_traffic_pad { 78.0 } else { 10.0 }))
                            .pr(px(if is_windows { 0.0 } else { 10.0 }))
                            .flex()
                            .items_center()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.0))
                                    .when(!self.sidebar_open, |row| {
                                        row.when(!cfg!(target_os = "macos"), |r| {
                                            r.child(self.render_dino_menu_button(
                                                "dino-app-menu-empty",
                                                cx,
                                            ))
                                        })
                                        .child(
                                            div()
                                                .id("sidebar-toggle-empty")
                                                .w(px(26.0))
                                                .h(px(26.0))
                                                .rounded(px(7.0))
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .cursor_pointer()
                                                .hover(move |s| s.bg(rgb(t.tab_hover_bg)))
                                                .tooltip(hover_tooltip(
                                                    lang.pick("Show Sidebar", "显示侧边栏"),
                                                    sc_sidebar,
                                                    t,
                                                ))
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.toggle_sidebar(cx)
                                                }))
                                                .child(icon_sidebar(t.text_dim)),
                                        )
                                        .when(!self.snapshots.is_empty(), |r| {
                                            r.child(self.render_session_switcher_button(None, cx))
                                        })
                                    }),
                            )
                            .child(self.window_drag_spacer(cx))
                            .when(phone_mode, |r| {
                                r.child(
                                    div()
                                        .id("phone-mode-toggle-empty")
                                        .w(px(28.0))
                                        .h(px(28.0))
                                        .rounded(px(999.0))
                                        .flex_shrink_0()
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .cursor_pointer()
                                        .bg(rgba(t.accent_soft))
                                        .hover(move |s| s.bg(rgb(t.tab_hover_bg)))
                                        .tooltip(hover_tooltip(
                                            lang.pick("Desktop Mode", "桌面模式"),
                                            None,
                                            t,
                                        ))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.toggle_phone_mode(cx)
                                        }))
                                        .child(icon_desktop_mode(t.accent)),
                                )
                            })
                            .when(is_windows, |r| {
                                r.child(render_windows_caption_controls(is_maximized, t, lang))
                            }),
                    )
                })
                .child(
                    div()
                        .flex_1()
                        .w_full()
                        .p(px(10.0))
                        .when(show_empty_top_bar, |el| el.pt(px(2.0)))
                        .child(self.render_empty_workspace(cx)),
                )
                .into_any_element()
        };

        // Pause background transcript polling only on AgentChatPaneViews NOT rendered in this frame,
        // without flipping currently visible chats `true -> false -> true` on every parent redraw.
        for (k, chat) in &self.agent_chats {
            if !self.rendered_chat_keys.contains(k) && chat.read(cx).is_visible {
                chat.update(cx, |v, _| {
                    v.is_visible = false;
                });
            }
        }

        let overlay_open = self.has_blocking_overlay();
        if self.was_overlay_open && !overlay_open {
            self.pending_terminal_focus = true;
        }
        self.was_overlay_open = overlay_open;

        if !overlay_open && (self.pending_terminal_focus || window.is_window_active()) {
            self.focus_active_terminal_if_idle(window, cx);
        }

        let active_drag_mode = self.floating_drag.as_ref().map(|d| d.mode);
        let active_split_horiz = self.split_drag.as_ref().map(|d| d.is_horizontal);

        let window_opacity = crate::config::clamp_window_opacity(self.config.window_opacity);
        let window_blur = crate::config::clamp_window_blur(self.config.window_blur);
        let desired_bg = crate::desired_window_background(window_opacity, window_blur);
        let effective_blur = if window_opacity >= 0.995 { 0 } else { window_blur };
        if self.applied_window_bg != desired_bg {
            window.set_background_appearance(desired_bg);
            self.applied_window_bg = desired_bg;
            self.applied_window_blur = None;
        }
        if self.applied_window_blur != Some(effective_blur) {
            crate::apply_native_window_blur(window_opacity, window_blur);
            self.applied_window_blur = Some(effective_blur);
        }
        let root_alpha = (window_opacity * 255.0).round().clamp(0.0, 255.0) as u32;
        let root_glass_bg = rgba((t.workspace_bg << 8) | root_alpha);
        let linux_csd_rounded = cfg!(target_os = "linux")
            && matches!(window.window_decorations(), gpui::Decorations::Client { .. })
            && !is_maximized
            && !is_fullscreen;
        div()
            .id("retty-root")
            .relative()
            .size_full()
            .bg(root_glass_bg)
            .when(linux_csd_rounded, |el| {
                el.rounded(px(16.0))
                    .overflow_hidden()
                    .border_1()
                    .border_color(if t.dark { rgba(0xFFFFFF18) } else { rgba(0x00000018) })
            })
            .track_focus(&self.root_focus)
            .capture_key_down(cx.listener(Self::handle_global_key))
            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, cx| {
                this.handle_floating_mouse_move(ev, cx);
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _: &MouseUpEvent, window, cx| {
                    this.finish_floating_drag(cx);
                    if window.is_window_active() && !this.has_blocking_overlay() {
                        this.focus_active_terminal_if_idle(window, cx);
                    }
                }),
            )
            // Standard macOS / desktop menu bar action handlers
            .on_action(cx.listener(|this, _: &menu::AboutRetty, _, cx| this.open_about_modal(cx)))
            .on_action(cx.listener(|this, _: &menu::CheckForUpdates, w, cx| this.open_check_for_updates(w, cx)))
            .on_action(cx.listener(|this, _: &menu::OpenSettings, w, cx| this.run_action(AppAction::OpenSettings, w, cx)))
            .on_action(cx.listener(|this, _: &menu::OpenActionMenu, w, cx| this.run_action(AppAction::ActionMenu, w, cx)))
            .on_action(cx.listener(|this, _: &menu::ShowWaiting, w, cx| this.run_action(AppAction::ShowWaiting, w, cx)))
            .on_action(cx.listener(|this, _: &menu::ToggleSidebar, w, cx| this.run_action(AppAction::ToggleSidebar, w, cx)))
            .on_action(cx.listener(|this, _: &menu::NewSession, w, cx| this.run_action(AppAction::NewSession, w, cx)))
            .on_action(cx.listener(|this, _: &menu::NewTab, w, cx| this.run_action(AppAction::NewTab, w, cx)))
            .on_action(cx.listener(|this, _: &menu::NewFloatingPane, w, cx| this.run_action(AppAction::NewFloatingPane, w, cx)))
            .on_action(cx.listener(|this, _: &menu::ToggleFloatPane, w, cx| this.run_action(AppAction::ToggleFloatPane, w, cx)))
            .on_action(cx.listener(|this, _: &menu::SplitRight, w, cx| this.run_action(AppAction::SplitRight, w, cx)))
            .on_action(cx.listener(|this, _: &menu::SplitDown, w, cx| this.run_action(AppAction::SplitDown, w, cx)))
            .on_action(cx.listener(|this, _: &menu::ZoomPane, w, cx| this.run_action(AppAction::ZoomPane, w, cx)))
            .on_action(cx.listener(|this, _: &menu::FindInTerminal, w, cx| this.run_action(AppAction::FindInTerminal, w, cx)))
            .on_action(cx.listener(|this, _: &menu::ClearTerminal, w, cx| this.run_action(AppAction::ClearTerminal, w, cx)))
            .on_action(cx.listener(|this, _: &menu::ClosePane, w, cx| this.run_action(AppAction::ClosePane, w, cx)))
            .on_action(cx.listener(|this, _: &menu::CloseTab, w, cx| this.run_action(AppAction::CloseTab, w, cx)))
            .on_action(cx.listener(|this, _: &menu::NextPane, w, cx| this.run_action(AppAction::NextPane, w, cx)))
            .on_action(cx.listener(|this, _: &menu::PrevPane, w, cx| this.run_action(AppAction::PrevPane, w, cx)))
            .on_action(cx.listener(|this, _: &menu::NextTab, w, cx| this.run_action(AppAction::NextTab, w, cx)))
            .on_action(cx.listener(|this, _: &menu::PrevTab, w, cx| this.run_action(AppAction::PrevTab, w, cx)))
            .on_action(cx.listener(|this, _: &menu::FontIncrease, w, cx| this.run_action(AppAction::FontIncrease, w, cx)))
            .on_action(cx.listener(|this, _: &menu::FontDecrease, w, cx| this.run_action(AppAction::FontDecrease, w, cx)))
            .on_action(cx.listener(|this, _: &menu::FontReset, w, cx| this.run_action(AppAction::FontReset, w, cx)))
            .on_action(cx.listener(|_, _: &menu::Minimize, w, _| w.minimize_window()))
            .on_action(cx.listener(|_, _: &menu::ZoomWindow, w, _| w.zoom_window()))
            .on_action(cx.listener(|_, _: &menu::ToggleFullscreen, w, _| w.toggle_fullscreen()))
            .on_action(cx.listener(|this, _: &menu::CopyText, w, cx| {
                if let Some(ref dlg) = this.rename_dialog {
                    let input = dlg.input.clone();
                    input.update(cx, |inp, cx| inp.copy_selected_to_clipboard(cx));
                    return;
                }
                if let Some(WorktreeModalState::Create {
                    ref branch_input,
                    ref path_input,
                    ..
                }) = this.worktree_modal
                {
                    for inp in [branch_input, path_input] {
                        if inp.read(cx).focus_handle.is_focused(w) {
                            let c = inp.clone();
                            c.update(cx, |v, cx| v.copy_selected_to_clipboard(cx));
                            return;
                        }
                    }
                }
                if let Some(ref s) = this.terminal_search {
                    if s.input.read(cx).focus_handle.is_focused(w) {
                        let input = s.input.clone();
                        input.update(cx, |inp, cx| inp.copy_selected_to_clipboard(cx));
                        return;
                    }
                }
                if let Some(input) = this.focused_host_form_input(w, cx) {
                    input.update(cx, |inp, cx| inp.copy_selected_to_clipboard(cx));
                    return;
                }
                if this.update_proxy_input.read(cx).focus_handle.is_focused(w) {
                    let input = this.update_proxy_input.clone();
                    input.update(cx, |inp, cx| inp.copy_selected_to_clipboard(cx));
                    return;
                }
                if this.is_sidebar_filter_focused(w, cx) {
                    let input = this.sidebar_filter_input.clone();
                    input.update(cx, |inp, cx| inp.copy_selected_to_clipboard(cx));
                    return;
                }
                if let (Some(hid), Some(bid)) = (this.selected_host_id.clone(), this.focused_block_id.clone()) {
                    let key = (hid, bid);
                    if this.agent_chat_panes.contains(&key) {
                        if let Some(chat) = this.agent_chats.get(&key).cloned() {
                            chat.update(cx, |v, cx| {
                                let _ = v.copy_selected_to_clipboard(w, cx);
                            });
                            return;
                        }
                    }
                    if let Some(term) = this.terminals.get(&key).cloned() {
                        term.update(cx, |tv, cx| tv.copy_to_clipboard(cx));
                    }
                }
            }))
            .on_action(cx.listener(|this, _: &menu::PasteText, w, cx| {
                if let Some(ref dlg) = this.rename_dialog {
                    let input = dlg.input.clone();
                    input.update(cx, |inp, cx| inp.paste_from_clipboard(w, cx));
                    return;
                }
                if let Some(WorktreeModalState::Create {
                    ref branch_input,
                    ref path_input,
                    ..
                }) = this.worktree_modal
                {
                    for inp in [branch_input, path_input] {
                        if inp.read(cx).focus_handle.is_focused(w) {
                            let c = inp.clone();
                            c.update(cx, |v, cx| v.paste_from_clipboard(w, cx));
                            return;
                        }
                    }
                }
                if let Some(ref s) = this.terminal_search {
                    if s.input.read(cx).focus_handle.is_focused(w) {
                        let input = s.input.clone();
                        input.update(cx, |inp, cx| inp.paste_from_clipboard(w, cx));
                        return;
                    }
                }
                if let Some(input) = this.focused_host_form_input(w, cx) {
                    input.update(cx, |inp, cx| inp.paste_from_clipboard(w, cx));
                    return;
                }
                if this.update_proxy_input.read(cx).focus_handle.is_focused(w) {
                    let input = this.update_proxy_input.clone();
                    input.update(cx, |inp, cx| inp.paste_from_clipboard(w, cx));
                    return;
                }
                if this.is_sidebar_filter_focused(w, cx) {
                    let input = this.sidebar_filter_input.clone();
                    input.update(cx, |inp, cx| inp.paste_from_clipboard(w, cx));
                    return;
                }
                // Route directly to whichever AgentChatPaneView (or its composer) currently holds
                // focus, even if clicking the composer didn't update `focused_block_id` in splits.
                let focused_chat = this.agent_chats.iter().find_map(|(k, chat)| {
                    if !this.agent_chat_panes.contains(k) {
                        return None;
                    }
                    let c = chat.read(cx);
                    if c.composer.read(cx).focus_handle.is_focused(w)
                        || c.chat_focus_handle.is_focused(w)
                    {
                        Some(chat.clone())
                    } else {
                        None
                    }
                });
                if let Some(chat) = focused_chat {
                    chat.update(cx, |v, cx| v.paste_into_composer(w, cx));
                    return;
                }
                if let (Some(hid), Some(bid)) = (this.selected_host_id.clone(), this.focused_block_id.clone()) {
                    let key = (hid, bid);
                    if this.agent_chat_panes.contains(&key) {
                        if let Some(chat) = this.agent_chats.get(&key).cloned() {
                            chat.update(cx, |v, cx| v.paste_into_composer(w, cx));
                            return;
                        }
                    }
                    if let Some(term) = this.terminals.get(&key).cloned() {
                        term.update(cx, |tv, cx| tv.paste_from_clipboard(cx));
                    }
                }
            }))
            .flex()
            .flex_row()
            .overflow_hidden()
            .child(self.render_sidebar(is_fullscreen, window, cx))
            .child(right_pane)
            .when(self.hovered_pane_wt_menu.is_some(), |el| {
                el.child(self.render_pane_wt_hover_menu(window, cx))
            })
            .when(self.waiting_open, |el| el.child(self.render_waiting_popover(cx)))
            .when(self.git_popover_open, |el| el.child(self.render_git_popover(cx)))
            .when(self.session_switcher_open, |el| {
                el.child(self.render_session_switcher_popover(window, cx))
            })
            .when(self.shell_picker_open, |el| {
                el.child(self.render_shell_picker_popover(window, cx))
            })
            .when(self.action_menu_open, |el| el.child(self.render_action_menu(cx)))
            .when_some(self.settings_open, |el, tab| el.child(self.render_settings_modal(tab, cx)))
            .when_some(self.server_install_guide.clone(), |el, guide| {
                el.child(self.render_server_install_guide_modal(guide, cx))
            })
            .when(self.about_open, |el| el.child(self.render_about_modal(cx)))
            .when(self.recent_updates_open, |el| el.child(self.render_recent_updates_modal(cx)))
            .when_some(self.context_menu.clone(), |el, menu| el.child(self.render_context_menu(menu, window, cx)))
            .when(self.rename_dialog.is_some(), |el| el.child(self.render_rename_dialog(cx)))
            .when(self.worktree_modal.is_some(), |el| el.child(self.render_worktree_modal(cx)))
            .when(self.image_preview.is_some(), |el| {
                el.child(self.render_image_preview_modal(window, cx))
            })
            .when(linux_csd_rounded, |el| {
                #[cfg(target_os = "linux")]
                {
                    el.children(self.render_linux_csd_resize_handles(cx))
                }
                #[cfg(not(target_os = "linux"))]
                {
                    el
                }
            })
            // Topmost drag-capture shield for smooth 60fps floating move/resize & split divider drag.
            // Because GPUI's `.occlude()` blocks hitboxes underneath from reporting `is_hovered`,
            // mouse_move / mouse_up / mouse_up_out MUST be bound directly on this topmost shield!
            .when(active_drag_mode.is_some() || active_split_horiz.is_some(), |el| {
                let shield = div()
                    .id("active-drag-shield")
                    .absolute()
                    .inset_0()
                    .occlude()
                    .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, cx| {
                        this.handle_floating_mouse_move(ev, cx);
                    }))
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|this, _: &MouseUpEvent, _, cx| {
                            this.finish_floating_drag(cx);
                        }),
                    )
                    .on_mouse_up_out(
                        MouseButton::Left,
                        cx.listener(|this, _: &MouseUpEvent, _, cx| {
                            this.finish_floating_drag(cx);
                        }),
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.finish_floating_drag(cx);
                        }),
                    );
                let shield = match (active_drag_mode, active_split_horiz) {
                    (Some(FloatingDragMode::Move), _) => shield.cursor_grabbing(),
                    (Some(FloatingDragMode::ResizeE | FloatingDragMode::ResizeW), _) => shield.cursor_ew_resize(),
                    (Some(FloatingDragMode::ResizeS), _) => shield.cursor_ns_resize(),
                    (Some(FloatingDragMode::ResizeSE), _) => shield.cursor_nwse_resize(),
                    (Some(FloatingDragMode::ResizeSW), _) => shield.cursor_nesw_resize(),
                    (None, Some(true)) => shield.cursor_col_resize(),
                    (None, Some(false)) => shield.cursor_row_resize(),
                    (None, None) => shield,
                };
                el.child(shield)
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{bounds, point, size};

    #[test]
    fn computes_five_pane_drop_zones_accurately() {
        let b = bounds(point(px(100.0), px(100.0)), size(px(400.0), px(200.0)));
        assert_eq!(compute_pane_drop_zone(point(px(300.0), px(200.0)), b), PaneDropZone::Center);
        assert_eq!(compute_pane_drop_zone(point(px(120.0), px(200.0)), b), PaneDropZone::Left);
        assert_eq!(compute_pane_drop_zone(point(px(480.0), px(200.0)), b), PaneDropZone::Right);
        assert_eq!(compute_pane_drop_zone(point(px(300.0), px(115.0)), b), PaneDropZone::Top);
        assert_eq!(compute_pane_drop_zone(point(px(300.0), px(285.0)), b), PaneDropZone::Bottom);
    }

    #[test]
    fn action_search_supports_bilingual_and_shortcut_queries() {
        let mut cfg = AppConfig::default();
        // Bilingual: English query works even when UI language is Chinese!
        assert!(action_matches_query(AppAction::NewTab, &cfg, Lang::Zh, "new tab"));
        assert!(action_matches_query(AppAction::NewTab, &cfg, Lang::Zh, "新建"));
        assert!(action_matches_query(AppAction::ClearTerminal, &cfg, Lang::Zh, "clear"));
        assert!(action_matches_query(AppAction::ClearTerminal, &cfg, Lang::Zh, "清除"));

        // Shortcut query with space ("cmd t" / "alt t") matches accurately without false positives
        cfg.keybindings.insert(AppAction::NewTab.id().into(), vec!["cmd+t".into(), "alt+t".into()]);
        cfg.keybindings.insert(AppAction::ActionMenu.id().into(), vec!["cmd+shift+p".into()]);
        assert!(action_matches_query(AppAction::NewTab, &cfg, Lang::Zh, "cmd t"));
        assert!(action_matches_query(AppAction::NewTab, &cfg, Lang::Zh, "cmd+t"));
        assert!(action_matches_query(AppAction::NewTab, &cfg, Lang::Zh, "alt t"));
        assert!(!action_matches_query(AppAction::ActionMenu, &cfg, Lang::Zh, "cmd t"));
        assert!(action_matches_query(AppAction::ActionMenu, &cfg, Lang::Zh, "cmd shift p"));
        assert!(action_matches_query(AppAction::CopyCurrentPath, &cfg, Lang::Zh, "copy path"));
        assert!(action_matches_query(AppAction::CopyCurrentPath, &cfg, Lang::Zh, "复制当前路径"));
    }

    #[test]
    fn sidebar_session_filter_matches_host_session_program_and_path() {
        let mut cfg = HostConfig::local_default();
        cfg.label = "Linux Box".into();
        let mut snap = HostSnapshot::new(cfg);
        snap.status = ConnStatus::Online;
        snap.sessions = vec![SessionSummary {
            session_id: "s1".into(),
            label: "Retty".into(),
            ..Default::default()
        }];
        snap.blocks.insert(
            "b1".into(),
            BlockMeta {
                title: "claude-code".into(),
                pwd: Some("/home/dev/proj/Retty".into()),
                ..Default::default()
            },
        );
        snap.views.insert(
            "s1".into(),
            crate::rex::protocol::SessionView {
                session_id: Some("s1".into()),
                label: Some("Retty".into()),
                active_window_id: Some("w1".into()),
                windows: vec![WindowView {
                    window_id: "w1".into(),
                    label: Some("Main Tab".into()),
                    focused_block_id: Some("b1".into()),
                    layers: vec![crate::rex::protocol::Layer {
                        blocks: vec![crate::rex::protocol::BlockInfo {
                            block_id: "b1".into(),
                            ..Default::default()
                        }],
                        ..Default::default()
                    }],
                    ..Default::default()
                }],
                ..Default::default()
            },
        );

        let s = &snap.sessions[0];
        assert!(session_matches_filter(&snap, s, ""));
        assert!(session_matches_filter(&snap, s, "retty"));
        assert!(session_matches_filter(&snap, s, "linux retty"));
        assert!(session_matches_filter(&snap, s, "claude"));
        assert!(session_matches_filter(&snap, s, "/home/dev"));
        assert!(!session_matches_filter(&snap, s, "nonexistent"));
    }

    #[test]
    fn cycles_and_focuses_panes_directionally_across_splits() {
        use crate::rex::protocol::{BlockInfo, Layer, LayoutSplit};

        // Layout: [ p1 (left 50%) | p2 (right-top 50%) / p3 (right-bottom 50%) ]
        let leaf = |id: &str| LayoutNode {
            rect: vec![0.0, 0.0, 1.0, 1.0],
            split_id: None,
            block_id: Some(id.into()),
            split: None,
        };
        let right_split = LayoutNode {
            rect: vec![0.0, 0.0, 1.0, 1.0],
            split_id: Some("s-v".into()),
            block_id: None,
            split: Some(LayoutSplit {
                direction: "vertical".into(),
                ratio: 0.5,
                before: Box::new(leaf("p2")),
                after: Box::new(leaf("p3")),
            }),
        };
        let root_split = LayoutNode {
            rect: vec![0.0, 0.0, 1.0, 1.0],
            split_id: Some("s-h".into()),
            block_id: None,
            split: Some(LayoutSplit {
                direction: "horizontal".into(),
                ratio: 0.5,
                before: Box::new(leaf("p1")),
                after: Box::new(right_split),
            }),
        };
        let win = WindowView {
            window_id: "w1".into(),
            label: None,
            focused_block_id: Some("p1".into()),
            zoomed_block_id: None,
            layers: vec![Layer {
                kind: "tiled".into(),
                layout: Some(root_split),
                blocks: vec![
                    BlockInfo { block_id: "p1".into(), ..Default::default() },
                    BlockInfo { block_id: "p2".into(), ..Default::default() },
                    BlockInfo { block_id: "p3".into(), ..Default::default() },
                ],
                ..Default::default()
            }],
        };

        // Cycling forward (Cmd+]) and backward (Cmd+[) wraps around cleanly
        assert_eq!(cycle_window_pane(&win, Some("p1"), true).as_deref(), Some("p2"));
        assert_eq!(cycle_window_pane(&win, Some("p2"), true).as_deref(), Some("p3"));
        assert_eq!(cycle_window_pane(&win, Some("p3"), true).as_deref(), Some("p1"));
        assert_eq!(cycle_window_pane(&win, Some("p1"), false).as_deref(), Some("p3"));
        assert_eq!(cycle_window_pane(&win, Some("p3"), false).as_deref(), Some("p2"));

        // Directional focus
        assert_eq!(find_pane_in_direction(&win, "p2", PaneFocusDirection::Down).as_deref(), Some("p3"));
        assert_eq!(find_pane_in_direction(&win, "p3", PaneFocusDirection::Up).as_deref(), Some("p2"));
        assert_eq!(find_pane_in_direction(&win, "p2", PaneFocusDirection::Left).as_deref(), Some("p1"));
        assert_eq!(find_pane_in_direction(&win, "p3", PaneFocusDirection::Left).as_deref(), Some("p1"));
        assert!(find_pane_in_direction(&win, "p1", PaneFocusDirection::Right).is_some());
        assert_eq!(find_pane_in_direction(&win, "p1", PaneFocusDirection::Left), None);
        assert_eq!(find_pane_in_direction(&win, "p2", PaneFocusDirection::Up), None);
        assert_eq!(find_pane_in_direction(&win, "p3", PaneFocusDirection::Down), None);

        // Shortcut verification: Cmd+[ / Cmd+] map to PrevPane / NextPane without colliding with Cmd+Shift+[ / Cmd+Shift+],
        // and directional focus actions default to empty shortcuts.
        assert_eq!(AppAction::PrevPane.macos_default_shortcuts(), &["cmd+["]);
        assert_eq!(AppAction::NextPane.macos_default_shortcuts(), &["cmd+]"]);
        assert!(AppAction::FocusPaneUp.macos_default_shortcuts().is_empty());
        assert!(AppAction::FocusPaneDown.macos_default_shortcuts().is_empty());
        assert!(AppAction::FocusPaneLeft.macos_default_shortcuts().is_empty());
        assert!(AppAction::FocusPaneRight.macos_default_shortcuts().is_empty());
    }

    #[test]
    fn detects_running_shell_commands_versus_idle_shells() {
        let idle_zsh = BlockMeta {
            process: Some("zsh".into()),
            ..Default::default()
        };
        assert!(!is_running_shell_command(Some(&idle_zsh), "zsh"));
        assert!(!is_running_shell_command(Some(&idle_zsh), "-zsh"));
        assert!(!is_running_shell_command(Some(&idle_zsh), "bash"));
        assert!(!is_running_shell_command(Some(&idle_zsh), "pwsh.exe"));
        assert!(!is_running_shell_command(
            Some(&idle_zsh),
            "\"C:\\Program Files\\PowerShell\\7\\pwsh.exe\" -NoLogo"
        ));
        assert!(!is_running_shell_command(
            Some(&idle_zsh),
            "C:\\Windows\\System32\\WindowsPowerShell\\v1.0\\powershell.exe"
        ));
        assert!(!is_running_shell_command(Some(&idle_zsh), "cmd.exe"));
        assert!(!is_running_shell_command(Some(&idle_zsh), "C:\\Windows\\System32\\cmd.exe"));
        assert!(!is_running_shell_command(Some(&idle_zsh), "pwsh-preview.exe"));
        assert!(!is_running_shell_command(Some(&idle_zsh), "conhost.exe"));

        // Quoted Windows path through `program_name` also resolves cleanly to `"pwsh"`, never running.
        let win_pwsh = BlockMeta {
            argv0: Some("\"C:\\Program Files\\PowerShell\\7\\pwsh.exe\" -NoLogo".into()),
            ..Default::default()
        };
        let win_prog = program_name(Some(&win_pwsh));
        assert_eq!(win_prog, "pwsh");
        assert!(!is_running_shell_command(Some(&win_pwsh), &win_prog));

        let running_cargo = BlockMeta {
            process: Some("cargo".into()),
            ..Default::default()
        };
        assert!(is_running_shell_command(Some(&running_cargo), "cargo"));

        let exited_cargo = BlockMeta {
            process: Some("cargo".into()),
            exited: true,
            ..Default::default()
        };
        assert!(!is_running_shell_command(Some(&exited_cargo), "cargo"));
    }

    #[test]
    fn picks_only_rendered_blocks_across_zoomed_and_minimized_floating_tabs() {
        use crate::rex::protocol::{BlockInfo, Layer};

        let blocks = HashMap::new();
        let leaf = |id: &str| LayoutNode {
            rect: vec![0.0, 0.0, 1.0, 1.0],
            split_id: None,
            block_id: Some(id.into()),
            split: None,
        };

        // 1. Zoomed tab: must pick zoomed_block_id even if remembered_bid / focused_block_id point elsewhere
        let zoomed_win = WindowView {
            window_id: "w1".into(),
            label: None,
            focused_block_id: Some("b1".into()),
            zoomed_block_id: Some("b2".into()),
            layers: vec![Layer {
                kind: "tiled".into(),
                layout: Some(leaf("b1")),
                blocks: vec![
                    BlockInfo { block_id: "b1".into(), ..Default::default() },
                    BlockInfo { block_id: "b2".into(), ..Default::default() },
                ],
                ..Default::default()
            }],
        };
        assert_eq!(
            state::pick_rendered_window_block(&zoomed_win, &blocks, Some("b1")).as_deref(),
            Some("b2")
        );

        // 2. Minimized floating layer: must not pick minimized floating block over visible tiled block
        let minimized_float_win = WindowView {
            window_id: "w2".into(),
            label: None,
            focused_block_id: Some("b-float".into()),
            zoomed_block_id: None,
            layers: vec![
                Layer {
                    kind: "tiled".into(),
                    layout: Some(leaf("b-tiled")),
                    blocks: vec![BlockInfo { block_id: "b-tiled".into(), ..Default::default() }],
                    ..Default::default()
                },
                Layer {
                    kind: "floating".into(),
                    state: Some("minimized".into()),
                    layout: Some(leaf("b-float")),
                    blocks: vec![BlockInfo { block_id: "b-float".into(), ..Default::default() }],
                    ..Default::default()
                },
            ],
        };
        assert_eq!(
            state::pick_rendered_window_block(&minimized_float_win, &blocks, Some("b-float")).as_deref(),
            Some("b-tiled")
        );
    }
}
