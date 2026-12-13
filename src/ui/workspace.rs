use crate::config::{
    normalize_host_url_for_backend, normalize_jump_host, split_inline_jump, AppAction, AppConfig,
    HostBackend, HostConfig, Shortcut,
};
use crate::discovery::DiscoveredRemote;
use crate::herdr::client::local_herdr_available;
use crate::menu;
use crate::rex::protocol::{status_rank, LayoutNode, SessionSummary, WindowView};
use crate::state::host::{
    block_title, display_program, format_relative_time, now_epoch_ms, pretty_path, program_name,
    representative_block, window_title, Backend, BlockMeta, ConnStatus, HostCommand, HostSnapshot,
};
use crate::ui::drag::{
    compute_reorder_before, DragGhostView, DragHost, DragPane, DragSession, DragTab,
};
use crate::ui::i18n::Lang;
use crate::ui::icons::{
    hover_tooltip, icon_alert, icon_arrow_down, icon_arrow_up, icon_close, icon_command,
    icon_edit, icon_eye, icon_globe, icon_laptop, icon_plus, icon_refresh, icon_search,
    icon_settings, icon_sidebar, icon_split_down, icon_split_right, icon_win_close,
    icon_win_maximize, icon_win_minimize, icon_zoom,
};
use crate::ui::terminal_view::TerminalView;
use crate::ui::theme::{program_badge, stacked_program_badges, Theme};
use gpui::{
    div, ease_out_quint, prelude::*, px, rgb, rgba, Animation, AnimationExt, AnyElement, Context,
    Entity, FocusHandle, Focusable, FontWeight, IntoElement, KeyDownEvent, MouseButton, Render,
    SharedString, Window, WindowAppearance, WindowControlArea,
};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

const SIDEBAR_WIDTH: f32 = 244.0;
const FONT_CHOICES: &[&str] = &["Menlo", "SF Mono", "JetBrains Mono", "Cascadia Mono", "Consolas"];

#[derive(Clone, Copy, PartialEq, Eq)]
enum SettingsTab {
    Appearance,
    Hosts,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AddHostPopupTab {
    Manual,
    Discover,
}

#[derive(Clone)]
struct ExitingSession {
    host_id: String,
    session_id: String,
    label: String,
}

#[derive(Clone)]
struct ExitingTab {
    session_id: String,
    window_id: String,
    title: String,
    program: String,
}

#[derive(Clone, Debug)]
struct PendingShortcutConflict {
    target_action: AppAction,
    replace_idx: Option<usize>,
    shortcut: Shortcut,
    conflicts: Vec<AppAction>,
}

/// Root 3-level Rex macOS-styled workspace:
///   Level 1 (Left Sidebar): Hosts & Sessions (pill rows, drag to reorder, animated collapse)
///   Level 2 (Top Right):    Modern rounded Horizontal Tabs (drag to reorder, drop panes onto tabs or "+")
///   Level 3 (Below Tabs):   Floating rounded-12 Split Pane cards (seamless titlebar sharing pane body bg!)
pub struct WorkspaceView {
    backend: Arc<Backend>,
    config: AppConfig,
    theme: Theme,
    snapshots: Vec<HostSnapshot>,

    selected_host_id: Option<String>,
    selected_session_id: Option<String>,
    selected_window_id: Option<String>,
    focused_block_id: Option<String>,

    sidebar_open: bool,
    sidebar_anim_gen: usize,

    // Top-bar Eye popover (all waiting/active agents across hosts)
    waiting_open: bool,

    // Top-bar ⌘ Action Menu (command palette with multi-shortcut editing & conflict prompt)
    action_menu_open: bool,
    action_query: String,
    action_selected_idx: usize,
    recording_shortcut: Option<(AppAction, Option<usize>)>,
    shortcut_conflict: Option<PendingShortcutConflict>,

    // Cached TerminalView entities per (host_id, block_id)
    terminals: HashMap<(String, String), Entity<TerminalView>>,

    // Transition tracking for session/tab/pane add, remove, zoom, and move animations
    seeded_hosts: HashSet<String>,
    known_sessions: HashSet<(String, String)>,
    entering_sessions: HashSet<(String, String)>,
    exiting_sessions: Vec<ExitingSession>,

    known_windows: HashSet<String>,
    entering_windows: HashSet<String>,
    exiting_tabs: Vec<ExitingTab>,

    known_blocks: HashMap<String, String>, // block_id -> window_id
    entering_blocks: HashSet<String>,
    closing_blocks: HashSet<String>,
    moved_blocks: HashMap<String, usize>,
    move_anim_seq: usize,

    last_zoomed: HashMap<String, Option<String>>, // window_id -> zoomed_block_id
    zoom_anim_gen: usize,

    // Settings modal state (Appearance & Themes + Hosts manager)
    system_dark: bool,
    settings_open: Option<SettingsTab>,
    add_host_popup: Option<AddHostPopupTab>,
    editing_host_id: Option<String>,
    add_host_address: String,
    add_host_label: String,
    add_host_jump: String,
    add_host_backend: HostBackend,
    add_host_focus_field: usize, // 0 = address, 1 = label, 2 = jump host
    add_host_error: Option<String>,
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

        let snapshots = backend.snapshots();
        let sidebar_open = config.sidebar_open;
        let root_focus = cx.focus_handle();
        let modal_focus = cx.focus_handle();

        let rx = backend.ui_notify_rx.clone();
        cx.spawn(async move |this, cx| {
            while rx.recv().await.is_ok() {
                while rx.try_recv().is_ok() {}
                let ok = this
                    .update(cx, |view, cx| {
                        view.refresh_from_backend(cx);
                    })
                    .is_ok();
                if !ok {
                    break;
                }
            }
        })
        .detach();

        let mut view = Self {
            backend,
            config,
            theme,
            snapshots,
            selected_host_id: None,
            selected_session_id: None,
            selected_window_id: None,
            focused_block_id: None,
            sidebar_open,
            sidebar_anim_gen: 0,
            waiting_open: false,
            action_menu_open: false,
            action_query: String::new(),
            action_selected_idx: 0,
            recording_shortcut: None,
            shortcut_conflict: None,
            terminals: HashMap::new(),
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
            system_dark,
            settings_open: None,
            add_host_popup: None,
            editing_host_id: None,
            add_host_address: String::new(),
            add_host_label: String::new(),
            add_host_jump: String::new(),
            add_host_backend: HostBackend::Rex,
            add_host_focus_field: 0,
            add_host_error: None,
            modal_focus,
            root_focus,
        };
        view.ensure_valid_selection();
        view
    }

    fn refresh_from_backend(&mut self, cx: &mut Context<Self>) {
        let prev = std::mem::replace(&mut self.snapshots, self.backend.snapshots());
        self.track_transitions(&prev, cx);
        self.ensure_valid_selection();

        let font_size = self.config.font_size;
        let font_family = self.config.font_family.clone();
        let theme = self.theme;
        let focused = self.focused_block_id.clone();
        for ((_, bid), entity) in &self.terminals {
            let is_focused = focused.as_deref() == Some(bid.as_str());
            entity.update(cx, |tv, cx| {
                tv.sync_appearance(font_size, &font_family, theme, is_focused);
                cx.notify();
            });
        }
        cx.notify();
    }

    /// Detect newly added, removed, moved, or zoomed sessions/tabs/panes to trigger GPUI animations.
    fn track_transitions(&mut self, prev: &[HostSnapshot], cx: &mut Context<Self>) {
        let mut added_sessions = Vec::new();
        let mut removed_sessions = Vec::new();
        let mut added_windows = Vec::new();
        let mut removed_tabs = Vec::new();
        let mut added_blocks = Vec::new();
        let mut moved_block_ids = Vec::new();
        let mut zoom_changed = false;

        for h in &self.snapshots {
            if h.status != ConnStatus::Online {
                continue;
            }
            let hid = &h.config.id;
            let first_load = !self.seeded_hosts.contains(hid);
            let prev_host = prev.iter().find(|p| p.config.id == *hid);

            let current_sids: HashSet<String> = h.sessions.iter().map(|s| s.session_id.clone()).collect();
            for s in &h.sessions {
                let key = (hid.clone(), s.session_id.clone());
                if !self.known_sessions.contains(&key) {
                    self.known_sessions.insert(key.clone());
                    if !first_load {
                        added_sessions.push(key);
                    }
                }
            }
            if !first_load {
                if let Some(ph) = prev_host {
                    for old_s in &ph.sessions {
                        if !current_sids.contains(&old_s.session_id) {
                            self.known_sessions.remove(&(hid.clone(), old_s.session_id.clone()));
                            removed_sessions.push(ExitingSession {
                                host_id: hid.clone(),
                                session_id: old_s.session_id.clone(),
                                label: if old_s.label.trim().is_empty() {
                                    "Default".to_string()
                                } else {
                                    old_s.label.clone()
                                },
                            });
                        }
                    }
                }
            }

            let mut current_wids = HashSet::new();
            let mut current_bids = HashSet::new();
            for (sid, view) in &h.views {
                let prev_view = prev_host.and_then(|ph| ph.views.get(sid));
                for w in &view.windows {
                    current_wids.insert(w.window_id.clone());
                    if !self.known_windows.contains(&w.window_id) {
                        self.known_windows.insert(w.window_id.clone());
                        if !first_load {
                            added_windows.push(w.window_id.clone());
                        }
                    }
                    // Detect zoom / unzoom changes
                    let prev_z = self.last_zoomed.insert(w.window_id.clone(), w.zoomed_block_id.clone());
                    if !first_load {
                        if let Some(old_z) = prev_z {
                            if old_z != w.zoomed_block_id {
                                zoom_changed = true;
                            }
                        }
                    }
                    for b in w.terminal_blocks() {
                        current_bids.insert(b.block_id.clone());
                        match self.known_blocks.get(&b.block_id) {
                            None => {
                                self.known_blocks.insert(b.block_id.clone(), w.window_id.clone());
                                if !first_load {
                                    added_blocks.push(b.block_id.clone());
                                }
                            }
                            Some(old_wid) if old_wid != &w.window_id => {
                                self.known_blocks.insert(b.block_id.clone(), w.window_id.clone());
                                if !first_load {
                                    moved_block_ids.push(b.block_id.clone());
                                }
                            }
                            _ => {}
                        }
                    }
                }
                if !first_load {
                    if let Some(pv) = prev_view {
                        for old_w in &pv.windows {
                            if !current_wids.contains(&old_w.window_id) {
                                self.known_windows.remove(&old_w.window_id);
                                self.last_zoomed.remove(&old_w.window_id);
                                if !self.exiting_tabs.iter().any(|et| et.window_id == old_w.window_id) {
                                    let meta = prev_host
                                        .and_then(|ph| representative_block(old_w, &ph.blocks).and_then(|id| ph.blocks.get(&id)));
                                    removed_tabs.push(ExitingTab {
                                        session_id: sid.clone(),
                                        window_id: old_w.window_id.clone(),
                                        title: window_title(old_w, meta),
                                        program: program_name(meta),
                                    });
                                }
                            }
                        }
                    }
                }
            }
            self.closing_blocks.retain(|bid| current_bids.contains(bid));
            self.seeded_hosts.insert(hid.clone());
        }

        if zoom_changed {
            self.zoom_anim_gen = self.zoom_anim_gen.wrapping_add(1);
        }
        for bid in moved_block_ids {
            self.mark_block_moved(bid);
        }
        for key in added_sessions {
            self.entering_sessions.insert(key.clone());
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(Duration::from_millis(240)).await;
                let _ = this.update(cx, |v, cx| {
                    v.entering_sessions.remove(&key);
                    cx.notify();
                });
            })
            .detach();
        }
        for ex in removed_sessions {
            let sid = ex.session_id.clone();
            let hid = ex.host_id.clone();
            self.exiting_sessions.push(ex);
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(Duration::from_millis(190)).await;
                let _ = this.update(cx, |v, cx| {
                    v.exiting_sessions.retain(|e| !(e.host_id == hid && e.session_id == sid));
                    cx.notify();
                });
            })
            .detach();
        }
        for wid in added_windows {
            self.entering_windows.insert(wid.clone());
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(Duration::from_millis(220)).await;
                let _ = this.update(cx, |v, cx| {
                    v.entering_windows.remove(&wid);
                    cx.notify();
                });
            })
            .detach();
        }
        for ex in removed_tabs {
            let wid = ex.window_id.clone();
            self.exiting_tabs.push(ex);
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(Duration::from_millis(180)).await;
                let _ = this.update(cx, |v, cx| {
                    v.exiting_tabs.retain(|e| e.window_id != wid);
                    cx.notify();
                });
            })
            .detach();
        }
        for bid in added_blocks {
            self.entering_blocks.insert(bid.clone());
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(Duration::from_millis(240)).await;
                let _ = this.update(cx, |v, cx| {
                    v.entering_blocks.remove(&bid);
                    cx.notify();
                });
            })
            .detach();
        }
    }

    fn mark_block_moved(&mut self, block_id: String) {
        self.move_anim_seq = self.move_anim_seq.wrapping_add(1);
        self.moved_blocks.insert(block_id, self.move_anim_seq);
    }

    /// Animate a pane fading/shrinking out smoothly for 130ms before sending CloseBlock to Rex.
    fn close_block_animated(&mut self, host_id: String, session_id: String, block_id: String, cx: &mut Context<Self>) {
        if !self.closing_blocks.insert(block_id.clone()) {
            return;
        }
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(130)).await;
            let _ = this.update(cx, |v, cx| {
                v.backend.send(HostCommand::CloseBlock {
                    host_id,
                    session_id,
                    block_id: block_id.clone(),
                });
                v.closing_blocks.remove(&block_id);
                cx.notify();
            });
        })
        .detach();
    }

    /// Animate a tab shrinking out smoothly as CloseWindow is sent to Rex.
    fn close_window_animated(
        &mut self,
        host_id: String,
        session_id: String,
        window_id: String,
        title: String,
        program: String,
        cx: &mut Context<Self>,
    ) {
        if !self.exiting_tabs.iter().any(|e| e.window_id == window_id) {
            self.exiting_tabs.push(ExitingTab {
                session_id: session_id.clone(),
                window_id: window_id.clone(),
                title,
                program,
            });
            let wid = window_id.clone();
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(Duration::from_millis(170)).await;
                let _ = this.update(cx, |v, cx| {
                    v.exiting_tabs.retain(|e| e.window_id != wid);
                    cx.notify();
                });
            })
            .detach();
        }
        self.backend.send(HostCommand::CloseWindow {
            host_id,
            session_id,
            window_id,
        });
        cx.notify();
    }

    fn ensure_valid_selection(&mut self) {
        let valid = self.selected_host_id.as_deref().and_then(|hid| {
            let h = self.snapshots.iter().find(|h| h.config.id == hid)?;
            let sid = self.selected_session_id.as_deref()?;
            if h.sessions.iter().any(|s| s.session_id == sid) {
                Some((h, sid.to_string()))
            } else {
                None
            }
        });

        if let Some((host, sid)) = valid {
            if let Some(v) = host.views.get(&sid) {
                let win_valid = self
                    .selected_window_id
                    .as_deref()
                    .map(|wid| v.windows.iter().any(|w| w.window_id == wid))
                    .unwrap_or(false);
                if !win_valid {
                    let active_win = v
                        .active_window_id
                        .as_deref()
                        .and_then(|aid| v.windows.iter().find(|w| w.window_id == aid))
                        .or_else(|| v.windows.first());
                    self.selected_window_id = active_win.map(|w| w.window_id.clone());
                    self.focused_block_id = active_win.and_then(|w| representative_block(w, &host.blocks));
                } else if let Some(wid) = self.selected_window_id.as_deref() {
                    if let Some(w) = v.windows.iter().find(|w| w.window_id == wid) {
                        let block_valid = self
                            .focused_block_id
                            .as_deref()
                            .map(|bid| w.terminal_blocks().iter().any(|b| b.block_id == bid))
                            .unwrap_or(false);
                        if !block_valid {
                            self.focused_block_id = representative_block(w, &host.blocks);
                        }
                    }
                }
            }
            return;
        }

        for h in &self.snapshots {
            if let Some(s) = h.sessions.first() {
                let hid = h.config.id.clone();
                let sid = s.session_id.clone();
                let view = h.views.get(&sid);
                let active_win = view.and_then(|v| {
                    v.active_window_id
                        .as_deref()
                        .and_then(|aid| v.windows.iter().find(|w| w.window_id == aid))
                        .or_else(|| v.windows.first())
                });
                let wid = active_win.map(|w| w.window_id.clone());
                let bid = active_win.and_then(|w| representative_block(w, &h.blocks));
                self.selected_host_id = Some(hid.clone());
                self.selected_session_id = Some(sid.clone());
                self.selected_window_id = wid;
                self.focused_block_id = bid.clone();
                if let Some(b) = bid {
                    self.backend.send(HostCommand::OwnBlock {
                        host_id: hid,
                        session_id: sid,
                        block_id: b,
                    });
                }
                return;
            }
        }
    }

    fn select_session(&mut self, host_id: String, session_id: String, cx: &mut Context<Self>) {
        self.selected_host_id = Some(host_id.clone());
        self.selected_session_id = Some(session_id.clone());
        if let Some(h) = self.snapshots.iter().find(|h| h.config.id == host_id) {
            let active_win = h.views.get(&session_id).and_then(|v| {
                v.active_window_id
                    .as_deref()
                    .and_then(|aid| v.windows.iter().find(|w| w.window_id == aid))
                    .or_else(|| v.windows.first())
            });
            self.selected_window_id = active_win.map(|w| w.window_id.clone());
            self.focused_block_id = active_win.and_then(|w| representative_block(w, &h.blocks));
            if let Some(bid) = self.focused_block_id.clone() {
                self.backend.mark_seen(&host_id, &bid);
                self.backend.send(HostCommand::OwnBlock {
                    host_id,
                    session_id,
                    block_id: bid,
                });
            }
        }
        cx.notify();
    }

    fn select_window(&mut self, window_id: String, cx: &mut Context<Self>) {
        self.selected_window_id = Some(window_id.clone());
        if let (Some(hid), Some(sid)) = (self.selected_host_id.clone(), self.selected_session_id.clone()) {
            if let Some(h) = self.snapshots.iter().find(|h| h.config.id == hid) {
                if let Some(win) = h.views.get(&sid).and_then(|v| v.windows.iter().find(|w| w.window_id == window_id)) {
                    let bid = representative_block(win, &h.blocks);
                    self.focused_block_id = bid.clone();
                    if let Some(b) = bid {
                        self.backend.mark_seen(&hid, &b);
                        self.backend.send(HostCommand::OwnBlock {
                            host_id: hid,
                            session_id: sid,
                            block_id: b,
                        });
                    }
                }
            }
        }
        cx.notify();
    }

    fn focus_pane(&mut self, host_id: String, session_id: String, window_id: String, block_id: String, cx: &mut Context<Self>) {
        self.selected_host_id = Some(host_id.clone());
        self.selected_session_id = Some(session_id.clone());
        self.selected_window_id = Some(window_id);
        self.focused_block_id = Some(block_id.clone());
        self.backend.mark_seen(&host_id, &block_id);
        self.backend.send(HostCommand::OwnBlock {
            host_id,
            session_id,
            block_id,
        });
        cx.notify();
    }

    fn toggle_sidebar(&mut self, cx: &mut Context<Self>) {
        self.sidebar_open = !self.sidebar_open;
        self.sidebar_anim_gen = self.sidebar_anim_gen.wrapping_add(1);
        self.config.sidebar_open = self.sidebar_open;
        let _ = self.config.save();
        cx.notify();
    }

    fn apply_resolved_theme(&mut self, cx: &mut Context<Self>) {
        let resolved = Theme::resolve(
            &self.config.appearance,
            &self.config.light_theme,
            &self.config.dark_theme,
            self.system_dark,
        );
        self.theme = resolved;
        self.backend.set_terminal_theme(resolved.terminal_spec());
        self.refresh_from_backend(cx);
    }

    fn select_appearance(&mut self, mode: &str, cx: &mut Context<Self>) {
        self.config.appearance = mode.to_string();
        let _ = self.config.save();
        self.apply_resolved_theme(cx);
    }

    fn select_light_theme(&mut self, theme: Theme, cx: &mut Context<Self>) {
        self.config.light_theme = theme.id.to_string();
        let _ = self.config.save();
        self.apply_resolved_theme(cx);
    }

    fn select_dark_theme(&mut self, theme: Theme, cx: &mut Context<Self>) {
        self.config.dark_theme = theme.id.to_string();
        let _ = self.config.save();
        self.apply_resolved_theme(cx);
    }

    fn lang(&self) -> Lang {
        Lang::resolve(&self.config.language)
    }

    fn shortcut_hint(&self, action: AppAction) -> Option<String> {
        self.config
            .shortcut_for(action)
            .map(|sc| sc.display_caps().join(""))
    }

    fn select_language(&mut self, lang_code: &str, cx: &mut Context<Self>) {
        self.config.language = lang_code.to_string();
        let _ = self.config.save();
        menu::apply_menus(self.lang(), cx);
        cx.notify();
    }

    fn select_font_family(&mut self, family: &str, cx: &mut Context<Self>) {
        self.config.font_family = family.to_string();
        let _ = self.config.save();
        self.refresh_from_backend(cx);
    }

    fn step_font_size(&mut self, delta: f32, cx: &mut Context<Self>) {
        self.config.font_size = (self.config.font_size + delta).clamp(10.0, 24.0);
        let _ = self.config.save();
        self.refresh_from_backend(cx);
    }

    fn open_settings(&mut self, tab: SettingsTab, window: &mut Window, cx: &mut Context<Self>) {
        self.waiting_open = false;
        self.action_menu_open = false;
        self.recording_shortcut = None;
        self.shortcut_conflict = None;
        self.settings_open = Some(tab);
        self.add_host_popup = None;
        self.editing_host_id = None;
        self.add_host_error = None;
        if tab == SettingsTab::Hosts {
            self.add_host_focus_field = 0;
        }
        window.focus(&self.modal_focus, cx);
        cx.notify();
    }

    fn open_add_host_popup(&mut self, tab: AddHostPopupTab, from_host_id: Option<String>, cx: &mut Context<Self>) {
        self.editing_host_id = None;
        self.add_host_error = None;
        if tab == AddHostPopupTab::Manual {
            self.add_host_address.clear();
            self.add_host_label.clear();
            self.add_host_jump.clear();
            self.add_host_focus_field = 0;
        } else {
            self.backend.send(HostCommand::DiscoverRemotes { from_host_id });
        }
        self.add_host_popup = Some(tab);
        cx.notify();
    }

    fn start_edit_host(&mut self, cfg: &HostConfig, cx: &mut Context<Self>) {
        self.add_host_popup = None;
        self.editing_host_id = Some(cfg.id.clone());
        self.add_host_address = cfg.url.clone();
        self.add_host_label = cfg.label.clone();
        self.add_host_jump = cfg.jump_host.clone().unwrap_or_default();
        self.add_host_backend = cfg.backend;
        self.add_host_focus_field = 1; // focus label first for fast rename!
        self.add_host_error = None;
        cx.notify();
    }

    fn toggle_waiting_popover(&mut self, cx: &mut Context<Self>) {
        self.waiting_open = !self.waiting_open;
        if self.waiting_open {
            self.action_menu_open = false;
            self.recording_shortcut = None;
            self.shortcut_conflict = None;
            self.settings_open = None;
        }
        cx.notify();
    }

    fn open_action_menu(&mut self, cx: &mut Context<Self>) {
        self.action_menu_open = !self.action_menu_open;
        if self.action_menu_open {
            self.waiting_open = false;
            self.settings_open = None;
            self.action_query.clear();
            self.action_selected_idx = 0;
            self.recording_shortcut = None;
            self.shortcut_conflict = None;
        } else {
            self.recording_shortcut = None;
            self.shortcut_conflict = None;
        }
        cx.notify();
    }

    fn filtered_actions(&self) -> Vec<AppAction> {
        let lang = self.lang();
        let q = self.action_query.trim().to_ascii_lowercase();
        AppAction::ALL
            .iter()
            .copied()
            .filter(|&a| {
                if q.is_empty() {
                    return true;
                }
                let matches_sc = self
                    .config
                    .shortcuts_for(a)
                    .iter()
                    .any(|s| s.to_spec().contains(&q));
                a.title().to_ascii_lowercase().contains(&q)
                    || lang.action_title(a).to_ascii_lowercase().contains(&q)
                    || a.category().to_ascii_lowercase().contains(&q)
                    || lang.action_category(a).to_ascii_lowercase().contains(&q)
                    || matches_sc
            })
            .collect()
    }

    fn run_action(&mut self, action: AppAction, window: &mut Window, cx: &mut Context<Self>) {
        match action {
            AppAction::ActionMenu => self.open_action_menu(cx),
            AppAction::ShowWaiting => self.toggle_waiting_popover(cx),
            AppAction::ToggleSidebar => self.toggle_sidebar(cx),
            AppAction::NewTab => {
                if let (Some(hid), Some(sid)) = (self.selected_host_id.clone(), self.selected_session_id.clone()) {
                    self.backend.send(HostCommand::NewWindow { host_id: hid, session_id: sid });
                }
            }
            AppAction::SplitRight | AppAction::SplitDown => {
                if let (Some(hid), Some(sid), Some(bid)) = (
                    self.selected_host_id.clone(),
                    self.selected_session_id.clone(),
                    self.focused_block_id.clone(),
                ) {
                    let dir = if action == AppAction::SplitDown { "vertical" } else { "horizontal" };
                    self.backend.send(HostCommand::SplitBlock {
                        host_id: hid,
                        session_id: sid,
                        anchor_block_id: bid,
                        direction: dir.into(),
                    });
                }
            }
            AppAction::ZoomPane => {
                if let (Some(hid), Some(sid), Some(bid)) = (
                    self.selected_host_id.clone(),
                    self.selected_session_id.clone(),
                    self.focused_block_id.clone(),
                ) {
                    self.zoom_anim_gen = self.zoom_anim_gen.wrapping_add(1);
                    self.backend.send(HostCommand::ZoomBlock {
                        host_id: hid,
                        session_id: sid,
                        block_id: bid,
                    });
                    cx.notify();
                }
            }
            AppAction::ClosePane => {
                if let (Some(hid), Some(sid), Some(bid)) = (
                    self.selected_host_id.clone(),
                    self.selected_session_id.clone(),
                    self.focused_block_id.clone(),
                ) {
                    self.close_block_animated(hid, sid, bid, cx);
                }
            }
            AppAction::CloseTab => {
                if let (Some(hid), Some(sid), Some(wid)) = (
                    self.selected_host_id.clone(),
                    self.selected_session_id.clone(),
                    self.selected_window_id.clone(),
                ) {
                    self.close_window_animated(hid, sid, wid, "Tab".into(), String::new(), cx);
                }
            }
            AppAction::NextTab | AppAction::PrevTab => {
                if let (Some(hid), Some(sid)) = (self.selected_host_id.as_deref(), self.selected_session_id.as_deref()) {
                    if let Some(h) = self.snapshots.iter().find(|h| h.config.id == hid) {
                        if let Some(v) = h.views.get(sid) {
                            if v.windows.len() > 1 {
                                let cur = self
                                    .selected_window_id
                                    .as_deref()
                                    .and_then(|wid| v.windows.iter().position(|w| w.window_id == wid))
                                    .unwrap_or(0);
                                let next = if action == AppAction::NextTab {
                                    (cur + 1) % v.windows.len()
                                } else {
                                    (cur + v.windows.len() - 1) % v.windows.len()
                                };
                                let wid = v.windows[next].window_id.clone();
                                self.select_window(wid, cx);
                            }
                        }
                    }
                }
            }
            AppAction::NewSession => {
                let target_host = self.selected_host_id.clone().or_else(|| {
                    self.snapshots
                        .iter()
                        .find(|h| h.status == ConnStatus::Online)
                        .map(|h| h.config.id.clone())
                });
                if let Some(hid) = target_host {
                    self.backend.send(HostCommand::NewSession {
                        host_id: hid,
                        label: None,
                    });
                }
            }
            AppAction::SyncHosts => {
                if let Some(hid) = self
                    .snapshots
                    .iter()
                    .find(|h| h.status == ConnStatus::Online)
                    .map(|h| h.config.id.clone())
                {
                    self.backend.send(HostCommand::ImportHosts { from_host_id: hid });
                }
            }
            AppAction::ManageHosts => self.open_settings(SettingsTab::Hosts, window, cx),
            AppAction::FontIncrease => self.step_font_size(1.0, cx),
            AppAction::FontDecrease => self.step_font_size(-1.0, cx),
            AppAction::FontReset => {
                self.config.font_size = 13.0;
                let _ = self.config.save();
                self.refresh_from_backend(cx);
            }
            AppAction::OpenSettings => self.open_settings(SettingsTab::Appearance, window, cx),
        }
    }

    fn get_or_create_terminal(
        &mut self,
        host_id: &str,
        session_id: &str,
        block_id: &str,
        cx: &mut Context<Self>,
    ) -> Entity<TerminalView> {
        let key = (host_id.to_string(), block_id.to_string());
        if let Some(existing) = self.terminals.get(&key) {
            return existing.clone();
        }
        let backend = self.backend.clone();
        let font_size = self.config.font_size;
        let font_family = self.config.font_family.clone();
        let theme = self.theme;
        let focused = self.focused_block_id.as_deref() == Some(block_id);
        let hid = host_id.to_string();
        let sid = session_id.to_string();
        let bid = block_id.to_string();
        let entity = cx.new(|cx| TerminalView::new(hid, sid, bid, backend, font_size, font_family, theme, focused, cx));
        self.terminals.insert(key, entity.clone());
        entity
    }

    fn handle_global_key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let ks = &ev.keystroke;
        if self.action_menu_open {
            self.handle_action_menu_key(ev, window, cx);
            return;
        }
        if self.waiting_open {
            if ks.key.eq_ignore_ascii_case("escape") {
                self.waiting_open = false;
                cx.notify();
                cx.stop_propagation();
            }
            return;
        }
        if self.settings_open.is_some() {
            self.handle_settings_key(ev, cx);
            return;
        }
        if let Some(action) = self.config.match_action(ks) {
            self.run_action(action, window, cx);
            cx.stop_propagation();
        }
    }

    fn handle_action_menu_key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let ks = &ev.keystroke;
        // Conflict confirmation prompt active: Enter confirms deleting conflicts, Esc cancels!
        if let Some(pending) = self.shortcut_conflict.clone() {
            cx.stop_propagation();
            if ks.key.eq_ignore_ascii_case("escape") {
                self.shortcut_conflict = None;
                cx.notify();
                return;
            }
            if ks.key.eq_ignore_ascii_case("enter") || ks.key.eq_ignore_ascii_case("return") {
                self.config.assign_shortcut(
                    pending.target_action,
                    pending.replace_idx,
                    pending.shortcut,
                    true,
                );
                let _ = self.config.save();
                self.shortcut_conflict = None;
                cx.notify();
                return;
            }
            return;
        }

        // Inline shortcut recording mode! `(action, Some(idx))` replaces idx, `(action, None)` adds a new shortcut.
        if let Some((target_action, replace_idx)) = self.recording_shortcut {
            cx.stop_propagation();
            if ks.key.eq_ignore_ascii_case("escape") {
                self.recording_shortcut = None;
                cx.notify();
                return;
            }
            if ks.key.eq_ignore_ascii_case("backspace") && !ks.modifiers.platform && !ks.modifiers.control && !ks.modifiers.alt {
                if let Some(idx) = replace_idx {
                    self.config.remove_shortcut_at(target_action, idx);
                } else {
                    self.config.clear_shortcuts(target_action);
                }
                let _ = self.config.save();
                self.recording_shortcut = None;
                cx.notify();
                return;
            }
            if let Some(shortcut) = Shortcut::from_keystroke(ks) {
                let conflicts = self.config.find_conflicts(target_action, &shortcut);
                self.recording_shortcut = None;
                if conflicts.is_empty() {
                    self.config
                        .assign_shortcut(target_action, replace_idx, shortcut, false);
                    let _ = self.config.save();
                } else {
                    self.shortcut_conflict = Some(PendingShortcutConflict {
                        target_action,
                        replace_idx,
                        shortcut,
                        conflicts,
                    });
                }
                cx.notify();
            }
            return;
        }

        cx.stop_propagation();
        match ks.key.to_ascii_lowercase().as_str() {
            "escape" => {
                self.action_menu_open = false;
                cx.notify();
            }
            "down" => {
                let len = self.filtered_actions().len();
                if len > 0 {
                    self.action_selected_idx = (self.action_selected_idx + 1) % len;
                    cx.notify();
                }
            }
            "up" => {
                let len = self.filtered_actions().len();
                if len > 0 {
                    self.action_selected_idx = (self.action_selected_idx + len - 1) % len;
                    cx.notify();
                }
            }
            "enter" | "return" => {
                let items = self.filtered_actions();
                if let Some(&act) = items.get(self.action_selected_idx) {
                    self.action_menu_open = false;
                    self.run_action(act, window, cx);
                    cx.notify();
                }
            }
            "backspace" => {
                self.action_query.pop();
                self.action_selected_idx = 0;
                cx.notify();
            }
            _ => {
                if let Some(ch) = ks.key_char.as_deref() {
                    if !ks.modifiers.platform && !ks.modifiers.control && !ks.modifiers.alt && !ch.chars().any(|c| c.is_control()) {
                        self.action_query.push_str(ch);
                        self.action_selected_idx = 0;
                        cx.notify();
                    }
                }
            }
        }
    }

    fn handle_settings_key(&mut self, ev: &KeyDownEvent, cx: &mut Context<Self>) {
        let ks = &ev.keystroke;
        if ks.key.eq_ignore_ascii_case("escape") {
            if self.editing_host_id.is_some() {
                self.editing_host_id = None;
                self.add_host_error = None;
            } else if self.add_host_popup.is_some() {
                self.add_host_popup = None;
                self.add_host_error = None;
            } else {
                self.settings_open = None;
                self.add_host_error = None;
            }
            cx.notify();
            cx.stop_propagation();
            return;
        }
        let form_active = self.settings_open == Some(SettingsTab::Hosts)
            && (self.editing_host_id.is_some()
                || self.add_host_popup == Some(AddHostPopupTab::Manual));
        if !form_active {
            return;
        }
        match ks.key.to_ascii_lowercase().as_str() {
            "tab" => {
                self.add_host_focus_field = (self.add_host_focus_field + 1) % 3;
                cx.notify();
                cx.stop_propagation();
            }
            "enter" | "return" => {
                self.submit_add_host(cx);
                cx.stop_propagation();
            }
            "backspace" => {
                let target = match self.add_host_focus_field {
                    0 => &mut self.add_host_address,
                    1 => &mut self.add_host_label,
                    _ => &mut self.add_host_jump,
                };
                target.pop();
                self.add_host_error = None;
                cx.notify();
                cx.stop_propagation();
            }
            "v" if ks.modifiers.platform || ks.modifiers.control => {
                if let Some(item) = cx.read_from_clipboard() {
                    if let Some(text) = item.text() {
                        let target = match self.add_host_focus_field {
                            0 => &mut self.add_host_address,
                            1 => &mut self.add_host_label,
                            _ => &mut self.add_host_jump,
                        };
                        target.push_str(text.trim());
                        self.add_host_error = None;
                        cx.notify();
                    }
                }
                cx.stop_propagation();
            }
            _ => {
                if let Some(ch) = ks.key_char.as_deref() {
                    if !ks.modifiers.control && !ks.modifiers.platform && !ch.chars().any(|c| c.is_control()) {
                        let target = match self.add_host_focus_field {
                            0 => &mut self.add_host_address,
                            1 => &mut self.add_host_label,
                            _ => &mut self.add_host_jump,
                        };
                        target.push_str(ch);
                        self.add_host_error = None;
                        cx.notify();
                        cx.stop_propagation();
                    }
                }
            }
        }
    }

    fn submit_add_host(&mut self, cx: &mut Context<Self>) {
        let backend = self.add_host_backend;
        let (base_addr, inline_jump) = split_inline_jump(&self.add_host_address);
        let jump_input = if !self.add_host_jump.trim().is_empty() {
            self.add_host_jump.clone()
        } else {
            inline_jump.unwrap_or_default()
        };
        let jump_host = match normalize_jump_host(&jump_input) {
            Ok(j) => j,
            Err(err) => {
                self.add_host_error = Some(err);
                cx.notify();
                return;
            }
        };
        match normalize_host_url_for_backend(&base_addr, backend) {
            Ok(url) => {
                if let Some(edit_id) = self.editing_host_id.take() {
                    let existing_icon = self
                        .snapshots
                        .iter()
                        .find(|h| h.config.id == edit_id)
                        .and_then(|h| h.config.icon.clone());
                    let mut cfg =
                        HostConfig::new_full(self.add_host_label.clone(), url, backend, jump_host);
                    cfg.id = edit_id;
                    cfg.icon = existing_icon;
                    self.backend.send(HostCommand::UpdateHost { config: cfg });
                } else {
                    let cfg =
                        HostConfig::new_full(self.add_host_label.clone(), url, backend, jump_host);
                    self.backend.send(HostCommand::AddHost { config: cfg });
                    self.add_host_popup = None;
                }
                self.add_host_address.clear();
                self.add_host_label.clear();
                self.add_host_jump.clear();
                self.add_host_error = None;
                cx.notify();
            }
            Err(err) => {
                self.add_host_error = Some(err);
                cx.notify();
            }
        }
    }

    fn add_discovered_remote(
        &mut self,
        remote: &DiscoveredRemote,
        override_backend: Option<HostBackend>,
        cx: &mut Context<Self>,
    ) {
        let backend = override_backend.unwrap_or(remote.backend);
        let cfg = HostConfig::new_full(
            remote.label.clone(),
            remote.url.clone(),
            backend,
            remote.jump_host.clone(),
        );
        self.backend.send(HostCommand::AddHost { config: cfg });
        cx.notify();
    }

    // ---- Level 1: Rex macOS-style Left Sidebar (Hosts & Sessions) ----

    fn render_sidebar(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.theme;
        let selected_hid = self.selected_host_id.clone();
        let selected_sid = self.selected_session_id.clone();
        let waiting_open = self.waiting_open;
        let action_menu_open = self.action_menu_open;
        let snapshots = self.snapshots.clone();
        let target_open = self.sidebar_open;
        let anim_id = SharedString::from(format!("sidebar-slide-{}", self.sidebar_anim_gen));

        let mut attentions: Vec<(String, String, String, String, String, BlockMeta)> = Vec::new();
        let mut any_active_agent = false;
        for h in &snapshots {
            if h.status != ConnStatus::Online {
                continue;
            }
            for s in &h.sessions {
                if let Some(v) = h.views.get(&s.session_id) {
                    for w in &v.windows {
                        for b in w.terminal_blocks() {
                            if let Some(m) = h.blocks.get(&b.block_id) {
                                if let Some(st) = m.top_status() {
                                    any_active_agent = true;
                                    if st.state == "blocked" || st.state == "error" {
                                        attentions.push((
                                            h.config.id.clone(),
                                            s.session_id.clone(),
                                            w.window_id.clone(),
                                            b.block_id.clone(),
                                            h.config.label.clone(),
                                            m.clone(),
                                        ));
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        let has_waiting = !attentions.is_empty();

        let first_online_host = snapshots
            .iter()
            .find(|h| h.status == ConnStatus::Online)
            .map(|h| h.config.id.clone());
        let first_online_rex_host = snapshots
            .iter()
            .find(|h| h.status == ConnStatus::Online && h.config.backend == HostBackend::Rex)
            .map(|h| h.config.id.clone());
        let new_session_host = selected_hid.clone().or_else(|| first_online_host.clone());

        let lang = self.lang();
        let sc_sidebar = self.shortcut_hint(AppAction::ToggleSidebar);
        let sc_waiting = self.shortcut_hint(AppAction::ShowWaiting);
        let sc_action = self.shortcut_hint(AppAction::ActionMenu);
        let sc_new_sess = self.shortcut_hint(AppAction::NewSession);
        let sc_settings = self.shortcut_hint(AppAction::OpenSettings);
        let sc_hosts = self.shortcut_hint(AppAction::ManageHosts);

        let inner = div()
            .w(px(SIDEBAR_WIDTH))
            .h_full()
            .flex_shrink_0()
            .bg(rgb(t.sidebar_bg))
            .flex()
            .flex_col()
            // Top bar matching Rex.app button placement:
            // [traffic lights] [sidebar]        [eye] [⌘] [+]
            .child(
                div()
                    .h(px(42.0))
                    .pl(px(if cfg!(target_os = "macos") { 78.0 } else { 12.0 }))
                    .pr(px(10.0))
                    .window_control_area(WindowControlArea::Drag)
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .id("sidebar-toggle-in")
                            .w(px(26.0))
                            .h(px(26.0))
                            .rounded(px(7.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                            .tooltip(hover_tooltip(
                                lang.pick("Hide Sidebar", "隐藏侧边栏"),
                                sc_sidebar,
                                t,
                            ))
                            .on_click(cx.listener(|this, _, _, cx| this.toggle_sidebar(cx)))
                            .child(icon_sidebar(t.text_dim)),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(2.0))
                            .child(
                                // Eye icon: opens the Waiting / Needs-Attention agents popover across all hosts
                                div()
                                    .id("eye-waiting-btn")
                                    .relative()
                                    .w(px(26.0))
                                    .h(px(26.0))
                                    .rounded(px(7.0))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .when(waiting_open, |el| el.bg(rgb(t.sidebar_active)))
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                    .tooltip(hover_tooltip(
                                        lang.pick("Waiting & Activity", "等待与运行状态"),
                                        sc_waiting,
                                        t,
                                    ))
                                    .on_click(cx.listener(|this, _, _, cx| this.toggle_waiting_popover(cx)))
                                    .child(icon_eye(if waiting_open { t.accent } else { t.text_dim }))
                                    .when(has_waiting || any_active_agent, |el| {
                                        el.child(
                                            div()
                                                .absolute()
                                                .top(px(4.0))
                                                .right(px(4.0))
                                                .w(px(5.5))
                                                .h(px(5.5))
                                                .rounded(px(99.0))
                                                .bg(rgb(if has_waiting { t.blocked } else { t.accent })),
                                        )
                                    }),
                            )
                            .child(
                                // ⌘ Command icon: opens Rex-style Action Menu with direct inline shortcut editing
                                div()
                                    .id("top-action-menu")
                                    .w(px(26.0))
                                    .h(px(26.0))
                                    .rounded(px(7.0))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .when(action_menu_open, |el| el.bg(rgb(t.sidebar_active)))
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                    .tooltip(hover_tooltip(
                                        lang.pick("Action Menu & Shortcuts", "操作菜单与快捷键"),
                                        sc_action,
                                        t,
                                    ))
                                    .on_click(cx.listener(|this, _, _, cx| this.open_action_menu(cx)))
                                    .child(icon_command(if action_menu_open { t.accent } else { t.text_dim })),
                            )
                            .child(
                                div()
                                    .id("sidebar-new-session")
                                    .w(px(26.0))
                                    .h(px(26.0))
                                    .rounded(px(7.0))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                    .tooltip(hover_tooltip(
                                        lang.pick("New Session", "新建会话"),
                                        sc_new_sess,
                                        t,
                                    ))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        if let Some(hid) = new_session_host.clone() {
                                            this.backend.send(HostCommand::NewSession {
                                                host_id: hid,
                                                label: None,
                                            });
                                        } else {
                                            this.open_settings(SettingsTab::Hosts, window, cx);
                                        }
                                    }))
                                    .child(icon_plus(t.text_dim, 15.0)),
                            ),
                    ),
            )
            // Scrollable Hosts → Sessions list
            .child(
                div()
                    .id("sidebar-scroll")
                    .flex_1()
                    .overflow_y_scroll()
                    .px(px(10.0))
                    .py(px(4.0))
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .when(!attentions.is_empty(), |el| {
                        el.child(
                            div()
                                .px(px(8.0))
                                .pt(px(2.0))
                                .pb(px(4.0))
                                .text_size(px(10.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(t.blocked))
                                .child(format!("NEEDS YOU · {}", attentions.len())),
                        )
                        .children(attentions.into_iter().map(|(hid, sid, wid, bid, host_lbl, meta)| {
                            let is_err = meta.top_status().map(|s| s.state.as_str()) == Some("error");
                            let accent = if is_err { t.error } else { t.blocked };
                            let prog = program_name(Some(&meta));
                            let title = block_title(Some(&meta));
                            div()
                                .id(SharedString::from(format!("attn-{hid}-{bid}")))
                                .px(px(10.0))
                                .py(px(7.0))
                                .mb(px(4.0))
                                .rounded(px(11.0))
                                .bg(rgba((accent << 8) | 0x1E))
                                .border_1()
                                .border_color(rgba((accent << 8) | 0x48))
                                .cursor_pointer()
                                .flex()
                                .items_center()
                                .gap(px(8.0))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.focus_pane(hid.clone(), sid.clone(), wid.clone(), bid.clone(), cx);
                                }))
                                .child(program_badge(&prog, &t))
                                .child(
                                    div()
                                        .flex_1()
                                        .overflow_hidden()
                                        .flex()
                                        .flex_col()
                                        .child(
                                            div()
                                                .text_size(px(12.0))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(rgb(t.text))
                                                .truncate()
                                                .child(title),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(10.5))
                                                .text_color(rgb(t.text_dim))
                                                .truncate()
                                                .child(host_lbl),
                                        ),
                                )
                        }))
                    })
                    .children(snapshots.into_iter().enumerate().map(|(idx, host)| {
                        let hid = host.config.id.clone();
                        let is_local = host.config.url.starts_with("local://");
                        let icon_color = match host.status {
                            ConnStatus::Offline => t.blocked,
                            ConnStatus::Connecting => t.text_faint,
                            ConnStatus::Online => t.text_dim,
                        };
                        let host_icon_el: AnyElement = match host.status {
                            ConnStatus::Offline => icon_alert(icon_color, 13.0).into_any_element(),
                            _ if is_local => icon_laptop(icon_color, 13.0).into_any_element(),
                            _ => icon_globe(icon_color, 13.0).into_any_element(),
                        };
                        let host_lbl_tip = host.config.label.clone();
                        let session_ids: Vec<String> = host.sessions.iter().map(|s| s.session_id.clone()).collect();
                        let sessions_to_show: Vec<SessionSummary> = host.sessions.clone();

                        div()
                            .flex()
                            .flex_col()
                            .when(idx > 0, |el| el.mt(px(14.0)))
                            .child(
                                div()
                                    .px(px(8.0))
                                    .py(px(4.0))
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(px(6.0))
                                            .overflow_hidden()
                                            .child(host_icon_el)
                                            .child(
                                                div()
                                                    .text_size(px(12.0))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(rgb(t.text_dim))
                                                    .truncate()
                                                    .child(host.config.label.clone()),
                                            )
                                            .when(host.config.backend == HostBackend::HerdrCore, |el| {
                                                el.child(
                                                    div()
                                                        .flex_shrink_0()
                                                        .px(px(5.0))
                                                        .py(px(0.5))
                                                        .rounded(px(4.0))
                                                        .bg(rgb(t.sidebar_hover))
                                                        .text_size(px(9.5))
                                                        .text_color(rgb(t.accent))
                                                        .child("hc"),
                                                )
                                            }),
                                    )
                                    .child({
                                        let hid_btn = hid.clone();
                                        let is_online = host.status == ConnStatus::Online;
                                        let tip_text = if is_online {
                                            format!(
                                                "{} ({host_lbl_tip})",
                                                lang.pick("New Session", "新建会话")
                                            )
                                        } else {
                                            format!(
                                                "{} ({host_lbl_tip})",
                                                lang.pick("Reconnect", "重新连接")
                                            )
                                        };
                                        div()
                                            .id(SharedString::from(format!("host-act-{hid}")))
                                            .w(px(22.0))
                                            .h(px(22.0))
                                            .rounded(px(6.0))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .cursor_pointer()
                                            .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                            .tooltip(hover_tooltip(tip_text, None, t))
                                            .on_click(cx.listener(move |this, _, _, _| {
                                                if is_online {
                                                    this.backend.send(HostCommand::NewSession {
                                                        host_id: hid_btn.clone(),
                                                        label: None,
                                                    });
                                                } else {
                                                    this.backend.send(HostCommand::Reconnect {
                                                        host_id: hid_btn.clone(),
                                                    });
                                                }
                                            }))
                                            .child(if is_online {
                                                icon_plus(t.text_faint, 13.0).into_any_element()
                                            } else {
                                                icon_refresh(t.text_faint, 12.5).into_any_element()
                                            })
                                    }),
                            )
                            .when(host.sessions.is_empty() && host.status != ConnStatus::Online, |el| {
                                let msg = host.error.clone().unwrap_or_else(|| "Connecting…".to_string());
                                el.child(
                                    div()
                                        .px(px(10.0))
                                        .py(px(3.0))
                                        .text_size(px(11.0))
                                        .text_color(rgb(if host.status == ConnStatus::Offline { t.blocked } else { t.text_faint }))
                                        .truncate()
                                        .child(msg),
                                )
                            })
                            // Modern Rex-style pill rows for Sessions
                            .children(sessions_to_show.into_iter().map(|session| {
                                let sid = session.session_id.clone();
                                let is_sel = selected_hid.as_deref() == Some(hid.as_str())
                                    && selected_sid.as_deref() == Some(sid.as_str());
                                let view = host.views.get(&sid);
                                let win_count = view.map(|v| v.windows.len()).unwrap_or(0);
                                let metas: Vec<&BlockMeta> = view
                                    .map(|v| {
                                        v.windows
                                            .iter()
                                            .flat_map(|w| w.terminal_blocks())
                                            .filter_map(|b| host.blocks.get(&b.block_id))
                                            .collect()
                                    })
                                    .unwrap_or_default();
                                let top_state = metas
                                    .iter()
                                    .filter_map(|m| m.top_status())
                                    .max_by_key(|s| status_rank(&s.state))
                                    .map(|s| s.state.clone());
                                let session_programs: Vec<String> = metas
                                    .iter()
                                    .map(|m| program_name(Some(m)))
                                    .collect();
                                let row_ring = if is_sel { t.sidebar_active } else { t.sidebar_bg };
                                let label = if session.label.trim().is_empty() {
                                    "Default".to_string()
                                } else {
                                    session.label.clone()
                                };
                                let subtitle = {
                                    let progs: Vec<String> = metas
                                        .iter()
                                        .map(|m| display_program(Some(m)))
                                        .filter(|s| !s.is_empty())
                                        .take(2)
                                        .collect();
                                    if !progs.is_empty() {
                                        progs.join(" · ")
                                    } else {
                                        metas
                                            .first()
                                            .and_then(|m| pretty_path(m.pwd.as_deref()))
                                            .unwrap_or_default()
                                    }
                                };

                                let drag_payload = DragSession {
                                    host_id: hid.clone(),
                                    session_id: sid.clone(),
                                    label: label.clone(),
                                };
                                let hid_click = hid.clone();
                                let sid_click = sid.clone();
                                let hid_drop = hid.clone();
                                let sid_drop = sid.clone();
                                let sids_drop = session_ids.clone();
                                let hid_check = hid.clone();
                                let sid_check = sid.clone();
                                let is_entering = self.entering_sessions.contains(&(hid.clone(), sid.clone()));

                                let row = div()
                                    .id(SharedString::from(format!("sess-{hid}-{sid}")))
                                    .px(px(10.0))
                                    .py(px(7.0))
                                    .rounded(px(12.0))
                                    .when(is_sel, |el| el.bg(rgb(t.sidebar_active)))
                                    .when(!is_sel, |el| el.hover(move |s| s.bg(rgb(t.sidebar_hover))))
                                    .cursor_pointer()
                                    .flex()
                                    .items_center()
                                    .gap(px(9.0))
                                    .on_drag(drag_payload, move |drag, _, _, cx| {
                                        cx.new(|_| DragGhostView {
                                            title: drag.label.clone().into(),
                                            subtitle: "Drop to reorder session".into(),
                                            program: None,
                                            theme: t,
                                        })
                                    })
                                    .drag_over::<DragSession>(move |style, drag, _, _| {
                                        if drag.host_id == hid_check && drag.session_id != sid_check {
                                            style.border_t_2().border_color(rgb(t.accent))
                                        } else {
                                            style
                                        }
                                    })
                                    .on_drop(cx.listener(move |this, drag: &DragSession, _, _| {
                                        if drag.host_id != hid_drop || drag.session_id == sid_drop {
                                            return;
                                        }
                                        if let Some(before) = compute_reorder_before(&sids_drop, &drag.session_id, &sid_drop, false) {
                                            this.backend.send(HostCommand::MoveSession {
                                                host_id: hid_drop.clone(),
                                                session_id: drag.session_id.clone(),
                                                before_session_id: before,
                                            });
                                        }
                                    }))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.select_session(hid_click.clone(), sid_click.clone(), cx);
                                    }))
                                    .child(stacked_program_badges(&session_programs, 20.0, row_ring, &t, false))
                                    .child(
                                        div()
                                            .flex_1()
                                            .overflow_hidden()
                                            .flex()
                                            .flex_col()
                                            .child(
                                                div()
                                                    .text_size(px(12.5))
                                                    .font_weight(if is_sel { FontWeight::SEMIBOLD } else { FontWeight::NORMAL })
                                                    .text_color(rgb(if is_sel { t.text } else { t.text_dim }))
                                                    .truncate()
                                                    .child(label),
                                            )
                                            .when(!subtitle.is_empty(), |el| {
                                                el.child(
                                                    div()
                                                        .text_size(px(10.5))
                                                        .text_color(rgb(t.text_faint))
                                                        .truncate()
                                                        .child(subtitle),
                                                )
                                            }),
                                    )
                                    .when_some(top_state.as_deref(), |el, st| match st {
                                        "working" => el.child(
                                            div()
                                                .text_size(px(11.0))
                                                .font_weight(FontWeight::BOLD)
                                                .text_color(rgb(t.working))
                                                .child("···")
                                                .with_animation(
                                                    SharedString::from(format!("work-pulse-{hid}-{sid}")),
                                                    Animation::new(Duration::from_millis(1200)).repeat(),
                                                    |el, delta| {
                                                        let alpha = 0.35 + 0.65 * (delta * std::f32::consts::TAU).sin().abs();
                                                        el.opacity(alpha)
                                                    },
                                                ),
                                        ),
                                        "blocked" => el.child(div().w(px(7.0)).h(px(7.0)).rounded(px(99.0)).bg(rgb(t.blocked))),
                                        "error" => el.child(div().w(px(7.0)).h(px(7.0)).rounded(px(99.0)).bg(rgb(t.error))),
                                        "done" => el.child(div().w(px(6.0)).h(px(6.0)).rounded(px(99.0)).bg(rgb(t.online))),
                                        _ => el,
                                    })
                                    .when(win_count > 0, |el| {
                                        el.child(
                                            div()
                                                .px(px(6.0))
                                                .py(px(1.0))
                                                .rounded(px(99.0))
                                                .bg(rgb(if is_sel { t.sidebar_bg } else { t.sidebar_hover }))
                                                .text_size(px(10.0))
                                                .text_color(rgb(t.text_faint))
                                                .child(format!("{win_count}")),
                                        )
                                    });

                                if is_entering {
                                    div()
                                        .overflow_hidden()
                                        .child(row)
                                        .with_animation(
                                            SharedString::from(format!("sess-in-{hid}-{sid}")),
                                            Animation::new(Duration::from_millis(200)).with_easing(ease_out_quint()),
                                            |el, d| el.max_h(px(56.0 * d)).opacity(d),
                                        )
                                        .into_any_element()
                                } else {
                                    row.into_any_element()
                                }
                            }))
                            // Smoothly collapsing ghost rows for recently removed sessions
                            .children(
                                self.exiting_sessions
                                    .iter()
                                    .filter(|e| e.host_id == hid)
                                    .cloned()
                                    .map(|ex| {
                                        div()
                                            .overflow_hidden()
                                            .child(
                                                div()
                                                    .px(px(10.0))
                                                    .py(px(7.0))
                                                    .rounded(px(12.0))
                                                    .flex()
                                                    .items_center()
                                                    .gap(px(9.0))
                                                    .child(program_badge("", &t))
                                                    .child(
                                                        div()
                                                            .text_size(px(12.5))
                                                            .text_color(rgb(t.text_dim))
                                                            .truncate()
                                                            .child(ex.label),
                                                    ),
                                            )
                                            .with_animation(
                                                SharedString::from(format!("sess-out-{}-{}", ex.host_id, ex.session_id)),
                                                Animation::new(Duration::from_millis(180)).with_easing(ease_out_quint()),
                                                |el, d| el.max_h(px(48.0 * (1.0 - d))).opacity(1.0 - d),
                                            )
                                    }),
                            )
                    })),
            )
            // Bottom bar matching Rex.app: bottom-left Settings icon, bottom-right Sync & Hosts (globe) icons!
            .child(
                div()
                    .h(px(38.0))
                    .px(px(12.0))
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .id("footer-settings")
                            .w(px(26.0))
                            .h(px(26.0))
                            .rounded(px(7.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                            .tooltip(hover_tooltip(
                                lang.pick("Settings", "设置"),
                                sc_settings,
                                t,
                            ))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_settings(SettingsTab::Appearance, window, cx);
                            }))
                            .child(icon_settings(t.text_dim)),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(4.0))
                            .when_some(first_online_rex_host, |el, hid| {
                                el.child(
                                    div()
                                        .id("footer-sync-hosts")
                                        .w(px(26.0))
                                        .h(px(26.0))
                                        .rounded(px(7.0))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .cursor_pointer()
                                        .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                        .tooltip(hover_tooltip(
                                            lang.pick("Sync Hosts from Rex", "从 Rex 同步主机"),
                                            None,
                                            t,
                                        ))
                                        .on_click(cx.listener(move |this, _, _, _| {
                                            this.backend.send(HostCommand::ImportHosts {
                                                from_host_id: hid.clone(),
                                            });
                                        }))
                                        .child(icon_refresh(t.text_dim, 14.0)),
                                )
                            })
                            .child(
                                div()
                                    .id("footer-hosts")
                                    .w(px(26.0))
                                    .h(px(26.0))
                                    .rounded(px(7.0))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                    .tooltip(hover_tooltip(
                                        lang.pick("Manage Hosts", "管理主机"),
                                        sc_hosts,
                                        t,
                                    ))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.open_settings(SettingsTab::Hosts, window, cx);
                                    }))
                                    .child(icon_globe(t.text_dim, 14.5)),
                            ),
                    ),
            );

        div()
            .h_full()
            .overflow_hidden()
            .child(inner)
            .with_animation(
                anim_id,
                Animation::new(Duration::from_millis(180)).with_easing(ease_out_quint()),
                move |el, delta| {
                    let w = if target_open {
                        SIDEBAR_WIDTH * delta
                    } else {
                        SIDEBAR_WIDTH * (1.0 - delta)
                    };
                    el.w(px(w))
                },
            )
    }

    // ---- Level 2: Modern Rounded Horizontal Tab Bar ----

    fn render_tab_bar(
        &self,
        host: &HostSnapshot,
        session: &SessionSummary,
        windows: &[WindowView],
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let t = self.theme;
        let lang = self.lang();
        let sc_sidebar = self.shortcut_hint(AppAction::ToggleSidebar);
        let sc_new_tab = self.shortcut_hint(AppAction::NewTab);
        let sc_close_tab = self.shortcut_hint(AppAction::CloseTab);
        let hid = host.config.id.clone();
        let sid = session.session_id.clone();
        let sel_wid = self.selected_window_id.clone();
        let ordered_wids: Vec<String> = windows.iter().map(|w| w.window_id.clone()).collect();
        let need_left_traffic_pad = !self.sidebar_open && cfg!(target_os = "macos");
        let is_windows = cfg!(target_os = "windows");
        let is_maximized = window.is_maximized();

        div()
            .h(px(42.0))
            .w_full()
            .bg(rgb(t.tabbar_bg))
            .pl(px(if need_left_traffic_pad { 78.0 } else { 4.0 }))
            .pr(px(if is_windows { 0.0 } else { 10.0 }))
            .window_control_area(WindowControlArea::Drag)
            .flex()
            .items_center()
            .gap(px(4.0))
            .when(!self.sidebar_open, |el| {
                el.child(
                    div()
                        .id("sidebar-toggle-out")
                        .w(px(26.0))
                        .h(px(26.0))
                        .mr(px(4.0))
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
                        .on_click(cx.listener(|this, _, _, cx| this.toggle_sidebar(cx)))
                        .child(icon_sidebar(t.text_dim)),
                )
            })
            .child(
                div()
                    .id("horizontal-tabs")
                    .flex_1()
                    .h_full()
                    .overflow_x_scroll()
                    .flex()
                    .items_center()
                    .gap(px(5.0))
                    .children(windows.iter().map(|w| {
                        let wid = w.window_id.clone();
                        let is_sel = sel_wid.as_deref() == Some(wid.as_str());
                        let rep_bid = representative_block(w, &host.blocks);
                        let meta = rep_bid.as_deref().and_then(|id| host.blocks.get(id));
                        let prog = program_name(meta);
                        let title = window_title(w, meta);
                        let term_blocks = w.terminal_blocks();
                        let pane_count = term_blocks.len();
                        let mut pane_programs: Vec<String> = Vec::with_capacity(pane_count);
                        if let Some(ref rbid) = rep_bid {
                            pane_programs.push(program_name(host.blocks.get(rbid)));
                        }
                        for b in &term_blocks {
                            if rep_bid.as_deref() != Some(b.block_id.as_str()) {
                                pane_programs.push(program_name(host.blocks.get(&b.block_id)));
                            }
                        }
                        let tab_ring = if is_sel { t.tab_active_bg } else { t.tabbar_bg };
                        let top_state = meta.and_then(|m| m.top_status()).map(|s| s.state.clone());

                        let drag_tab = DragTab {
                            host_id: hid.clone(),
                            session_id: sid.clone(),
                            window_id: wid.clone(),
                            title: title.clone(),
                            program: prog.clone(),
                        };

                        let wid_sel = wid.clone();
                        let wid_close = wid.clone();
                        let hid_close = hid.clone();
                        let sid_close = sid.clone();

                        let hid_tab_chk = hid.clone();
                        let sid_tab_chk = sid.clone();
                        let wid_tab_chk = wid.clone();
                        let hid_tab_drop = hid.clone();
                        let sid_tab_drop = sid.clone();
                        let wid_tab_drop = wid.clone();
                        let wids_drop = ordered_wids.clone();

                        let hid_pane_chk = hid.clone();
                        let sid_pane_chk = sid.clone();
                        let wid_pane_chk = wid.clone();
                        let hid_pane_drop = hid.clone();
                        let sid_pane_drop = sid.clone();
                        let wid_pane_drop = wid.clone();
                        let anchor_bid = rep_bid.clone();
                        let title_close = title.clone();
                        let prog_close = prog.clone();
                        let is_entering_tab = self.entering_windows.contains(&wid);

                        let tab_el = div()
                            .id(SharedString::from(format!("tab-{wid}")))
                            .h(px(30.0))
                            .px(px(11.0))
                            .rounded(px(10.0))
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .gap(px(7.0))
                            .cursor_pointer()
                            .when(is_sel, |el| {
                                el.bg(rgb(t.tab_active_bg))
                                    .border_1()
                                    .border_color(rgb(t.border_subtle))
                                    .shadow_xs()
                            })
                            .when(!is_sel, |el| el.hover(move |s| s.bg(rgb(t.tab_hover_bg))))
                            .on_drag(drag_tab, move |drag, _, _, cx| {
                                cx.new(|_| DragGhostView {
                                    title: drag.title.clone().into(),
                                    subtitle: "Drop onto another tab to reorder".into(),
                                    program: Some(drag.program.clone()),
                                    theme: t,
                                })
                            })
                            .drag_over::<DragTab>(move |style, drag, _, _| {
                                if drag.host_id == hid_tab_chk && drag.session_id == sid_tab_chk && drag.window_id != wid_tab_chk {
                                    style.border_l_2().border_color(rgb(t.accent))
                                } else {
                                    style
                                }
                            })
                            .on_drop(cx.listener(move |this, drag: &DragTab, _, _| {
                                if drag.host_id != hid_tab_drop || drag.session_id != sid_tab_drop || drag.window_id == wid_tab_drop {
                                    return;
                                }
                                if let Some(before) = compute_reorder_before(&wids_drop, &drag.window_id, &wid_tab_drop, false) {
                                    this.backend.send(HostCommand::MoveWindow {
                                        host_id: hid_tab_drop.clone(),
                                        session_id: sid_tab_drop.clone(),
                                        window_id: drag.window_id.clone(),
                                        before_window_id: before,
                                    });
                                }
                            }))
                            .drag_over::<DragPane>(move |style, drag, _, _| {
                                if drag.host_id == hid_pane_chk && drag.session_id == sid_pane_chk && drag.source_window_id != wid_pane_chk {
                                    style.bg(rgba(t.accent_soft)).border_1().border_color(rgb(t.accent))
                                } else {
                                    style
                                }
                            })
                            .on_drop(cx.listener(move |this, drag: &DragPane, _, cx| {
                                if drag.host_id != hid_pane_drop || drag.session_id != sid_pane_drop || drag.source_window_id == wid_pane_drop {
                                    return;
                                }
                                if let Some(anchor) = anchor_bid.clone() {
                                    if anchor != drag.block_id {
                                        this.mark_block_moved(drag.block_id.clone());
                                        this.backend.send(HostCommand::MoveBlock {
                                            host_id: hid_pane_drop.clone(),
                                            session_id: sid_pane_drop.clone(),
                                            block_id: drag.block_id.clone(),
                                            anchor_block_id: anchor,
                                            direction: "horizontal".into(),
                                            side: "after".into(),
                                        });
                                        this.focus_pane(
                                            hid_pane_drop.clone(),
                                            sid_pane_drop.clone(),
                                            wid_pane_drop.clone(),
                                            drag.block_id.clone(),
                                            cx,
                                        );
                                    }
                                }
                            }))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.select_window(wid_sel.clone(), cx);
                            }))
                            .child(stacked_program_badges(&pane_programs, 18.0, tab_ring, &t, true))
                            .child(
                                div()
                                    .max_w(px(170.0))
                                    .text_size(px(12.0))
                                    .font_weight(if is_sel { FontWeight::MEDIUM } else { FontWeight::NORMAL })
                                    .text_color(rgb(if is_sel { t.text } else { t.text_dim }))
                                    .truncate()
                                    .child(title),
                            )
                            .when(pane_count > 3, |el| {
                                el.child(
                                    div()
                                        .px(px(5.0))
                                        .py(px(1.0))
                                        .rounded(px(99.0))
                                        .bg(rgb(t.sidebar_active))
                                        .text_size(px(9.5))
                                        .text_color(rgb(t.accent))
                                        .child(format!("+{}", pane_count - 3)),
                                )
                            })
                            .when_some(top_state.as_deref(), |el, st| match st {
                                "working" => el.child(div().text_size(px(10.0)).text_color(rgb(t.working)).child("···")),
                                "blocked" => el.child(div().w(px(6.0)).h(px(6.0)).rounded(px(99.0)).bg(rgb(t.blocked))),
                                "error" => el.child(div().w(px(6.0)).h(px(6.0)).rounded(px(99.0)).bg(rgb(t.error))),
                                _ => el,
                            })
                            .child(
                                div()
                                    .id(SharedString::from(format!("tab-close-{wid}")))
                                    .w(px(18.0))
                                    .h(px(18.0))
                                    .rounded(px(5.0))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .hover(move |s| s.bg(rgb(t.sidebar_active)))
                                    .tooltip(hover_tooltip(
                                        lang.pick("Close Tab", "关闭标签页"),
                                        sc_close_tab.clone(),
                                        t,
                                    ))
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.close_window_animated(
                                            hid_close.clone(),
                                            sid_close.clone(),
                                            wid_close.clone(),
                                            title_close.clone(),
                                            prog_close.clone(),
                                            cx,
                                        );
                                    }))
                                    .child(icon_close(t.text_faint, 11.0)),
                            );

                        if is_entering_tab {
                            div()
                                .overflow_hidden()
                                .flex_shrink_0()
                                .child(tab_el)
                                .with_animation(
                                    SharedString::from(format!("tab-in-{wid}")),
                                    Animation::new(Duration::from_millis(190)).with_easing(ease_out_quint()),
                                    |el, d| el.max_w(px(230.0 * d)).opacity(d),
                                )
                                .into_any_element()
                        } else {
                            tab_el.into_any_element()
                        }
                    }))
                    // Smoothly shrinking ghost tabs for recently closed windows
                    .children(
                        self.exiting_tabs
                            .iter()
                            .filter(|et| et.session_id == sid)
                            .cloned()
                            .map(|ex| {
                                div()
                                    .overflow_hidden()
                                    .flex_shrink_0()
                                    .child(
                                        div()
                                            .h(px(30.0))
                                            .px(px(11.0))
                                            .rounded(px(10.0))
                                            .bg(rgb(t.tab_hover_bg))
                                            .flex()
                                            .items_center()
                                            .gap(px(7.0))
                                            .child(program_badge(&ex.program, &t))
                                            .child(
                                                div()
                                                    .max_w(px(140.0))
                                                    .text_size(px(12.0))
                                                    .text_color(rgb(t.text_dim))
                                                    .truncate()
                                                    .child(ex.title),
                                            ),
                                    )
                                    .with_animation(
                                        SharedString::from(format!("tab-out-{}", ex.window_id)),
                                        Animation::new(Duration::from_millis(160)).with_easing(ease_out_quint()),
                                        |el, d| el.max_w(px(180.0 * (1.0 - d))).opacity(1.0 - d),
                                    )
                            }),
                    )
                    .child({
                        let hid_new = hid.clone();
                        let sid_new = sid.clone();
                        let hid_drop = hid.clone();
                        let sid_drop = sid.clone();
                        let hid_chk = hid.clone();
                        let sid_chk = sid.clone();
                        div()
                            .id("new-tab-btn")
                            .w(px(26.0))
                            .h(px(26.0))
                            .ml(px(2.0))
                            .rounded(px(8.0))
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .hover(move |s| s.bg(rgb(t.tab_hover_bg)))
                            .tooltip(hover_tooltip(
                                lang.pick("New Tab (or drop pane here)", "新建标签页（也可拖入窗格）"),
                                sc_new_tab,
                                t,
                            ))
                            .drag_over::<DragPane>(move |style, drag, _, _| {
                                if drag.host_id == hid_chk && drag.session_id == sid_chk {
                                    style.bg(rgba(t.accent_soft)).border_1().border_color(rgb(t.accent))
                                } else {
                                    style
                                }
                            })
                            .on_drop(cx.listener(move |this, drag: &DragPane, _, _| {
                                if drag.host_id == hid_drop && drag.session_id == sid_drop {
                                    this.mark_block_moved(drag.block_id.clone());
                                    this.backend.send(HostCommand::BreakPaneToNewWindow {
                                        host_id: hid_drop.clone(),
                                        session_id: sid_drop.clone(),
                                        block_id: drag.block_id.clone(),
                                    });
                                }
                            }))
                            .on_click(cx.listener(move |this, _, _, _| {
                                this.backend.send(HostCommand::NewWindow {
                                    host_id: hid_new.clone(),
                                    session_id: sid_new.clone(),
                                });
                            }))
                            .child(icon_plus(t.text_dim, 14.5))
                    }),
            )
            .when(is_windows, |el| {
                el.child(render_windows_caption_controls(is_maximized, t, lang))
            })
    }

    // ---- Level 3: Modern Floating Rounded Split Pane Cards (matching Rex.app!) ----

    fn render_pane_tree(
        &mut self,
        host: &HostSnapshot,
        session_id: &str,
        win: &WindowView,
        node: &LayoutNode,
        pane_count: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if let Some(split) = &node.split {
            let is_horizontal = split.direction == "horizontal";
            let before_el = self.render_pane_tree(host, session_id, win, &split.before, pane_count, cx);
            let after_el = self.render_pane_tree(host, session_id, win, &split.after, pane_count, cx);
            let ratio = split.ratio.clamp(0.1, 0.9) as f32;
            let container = if is_horizontal {
                div().size_full().flex().flex_row().gap(px(8.0))
            } else {
                div().size_full().flex().flex_col().gap(px(8.0))
            };
            return container
                .child(div().flex_basis(px(0.0)).flex_grow(ratio).size_full().overflow_hidden().child(before_el))
                .child(div().flex_basis(px(0.0)).flex_grow(1.0 - ratio).size_full().overflow_hidden().child(after_el))
                .into_any_element();
        }

        if let Some(bid) = &node.block_id {
            return self
                .render_single_pane(host, session_id, win, bid, pane_count, cx)
                .into_any_element();
        }
        div().size_full().into_any_element()
    }

    fn render_single_pane(
        &mut self,
        host: &HostSnapshot,
        session_id: &str,
        win: &WindowView,
        block_id: &str,
        pane_count: usize,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let t = self.theme;
        let hid = host.config.id.clone();
        let sid = session_id.to_string();
        let wid = win.window_id.clone();
        let bid = block_id.to_string();
        let is_focused = self.focused_block_id.as_deref() == Some(block_id);
        let is_zoomed = win.zoomed_block_id.as_deref() == Some(block_id);

        let meta = host.blocks.get(block_id);
        let prog = program_name(meta);
        let title = block_title(meta);
        let pwd = pretty_path(meta.and_then(|m| m.pwd.as_deref()));
        let subtitle_path = pwd.filter(|p| !title.contains(p) && !p.is_empty());

        let terminal_entity = self.get_or_create_terminal(&hid, &sid, &bid, cx);
        let drag_pane = DragPane {
            host_id: hid.clone(),
            session_id: sid.clone(),
            source_window_id: wid.clone(),
            block_id: bid.clone(),
            title: title.clone(),
            program: prog.clone(),
        };

        let hid_split_h = hid.clone();
        let sid_split_h = sid.clone();
        let bid_split_h = bid.clone();
        let hid_split_v = hid.clone();
        let sid_split_v = sid.clone();
        let bid_split_v = bid.clone();
        let hid_zoom = hid.clone();
        let sid_zoom = sid.clone();
        let bid_zoom = bid.clone();
        let hid_close = hid.clone();
        let sid_close = sid.clone();
        let bid_close = bid.clone();

        let hid_focus = hid.clone();
        let sid_focus = sid.clone();
        let wid_focus = wid.clone();
        let bid_focus = bid.clone();

        let hid_drop_chk = hid.clone();
        let sid_drop_chk = sid.clone();
        let bid_drop_chk = bid.clone();
        let hid_drop = hid.clone();
        let sid_drop = sid.clone();
        let wid_drop = wid.clone();
        let bid_drop = bid.clone();

        let lang = self.lang();
        let sc_split_h = self.shortcut_hint(AppAction::SplitRight);
        let sc_split_v = self.shortcut_hint(AppAction::SplitDown);
        let sc_zoom = self.shortcut_hint(AppAction::ZoomPane);
        let sc_close_pane = self.shortcut_hint(AppAction::ClosePane);
        let pane_group = SharedString::from(format!("pane-grp-{hid}-{bid}"));
        let is_entering_pane = self.entering_blocks.contains(&bid);
        let is_closing_pane = self.closing_blocks.contains(&bid);
        let moved_seq = self.moved_blocks.get(&bid).copied();
        let can_zoom = pane_count > 1 || is_zoomed;

        // Each split pane is its own modern floating rounded-[12px] card with unified background!
        let card = div()
            .id(SharedString::from(format!("pane-{hid}-{bid}")))
            .group(pane_group.clone())
            .size_full()
            .rounded(px(12.0))
            .bg(rgb(t.pane_bg))
            .border_1()
            .border_color(rgb(t.border_subtle))
            .shadow_xs()
            .flex()
            .flex_col()
            .overflow_hidden()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    if this.focused_block_id.as_deref() != Some(bid_focus.as_str()) {
                        this.focus_pane(
                            hid_focus.clone(),
                            sid_focus.clone(),
                            wid_focus.clone(),
                            bid_focus.clone(),
                            cx,
                        );
                    }
                }),
            )
            .drag_over::<DragPane>(move |style, drag, _, _| {
                if drag.host_id == hid_drop_chk && drag.session_id == sid_drop_chk && drag.block_id != bid_drop_chk {
                    style.border_2().border_color(rgb(t.accent))
                } else {
                    style
                }
            })
            .on_drop(cx.listener(move |this, drag: &DragPane, _, cx| {
                if drag.host_id != hid_drop || drag.session_id != sid_drop || drag.block_id == bid_drop {
                    return;
                }
                this.mark_block_moved(drag.block_id.clone());
                if drag.source_window_id == wid_drop {
                    this.mark_block_moved(bid_drop.clone());
                    this.backend.send(HostCommand::SwapBlocks {
                        host_id: hid_drop.clone(),
                        session_id: sid_drop.clone(),
                        block_id: drag.block_id.clone(),
                        other_block_id: bid_drop.clone(),
                    });
                } else {
                    this.backend.send(HostCommand::MoveBlock {
                        host_id: hid_drop.clone(),
                        session_id: sid_drop.clone(),
                        block_id: drag.block_id.clone(),
                        anchor_block_id: bid_drop.clone(),
                        direction: "horizontal".into(),
                        side: "after".into(),
                    });
                }
                this.focus_pane(hid_drop.clone(), sid_drop.clone(), wid_drop.clone(), drag.block_id.clone(), cx);
            }))
            // Seamless Rex macOS pane titlebar: inherits parent card's rounded pane_bg (no square corners!)
            .child(
                div()
                    .id(SharedString::from(format!("pane-hdr-{bid}")))
                    .h(px(36.0))
                    .w_full()
                    .px(px(12.0))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .cursor_grab()
                    .on_drag(drag_pane, move |drag, _, _, cx| {
                        cx.new(|_| DragGhostView {
                            title: drag.title.clone().into(),
                            subtitle: "Drop onto a tab, +, or another pane".into(),
                            program: Some(drag.program.clone()),
                            theme: t,
                        })
                    })
                    .child(
                        div()
                            .flex_1()
                            .overflow_hidden()
                            .flex()
                            .items_center()
                            .gap(px(7.0))
                            .child(program_badge(&prog, &t))
                            .child(
                                div()
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(if is_focused { t.text } else { t.text_dim }))
                                    .truncate()
                                    .child(title),
                            )
                            .when_some(subtitle_path, |el, p| {
                                el.child(
                                    div()
                                        .text_size(px(12.0))
                                        .text_color(rgb(t.text_dim))
                                        .truncate()
                                        .child(p),
                                )
                            }),
                    )
                    // Rex macOS top-right crisp geometric buttons: hidden when unfocused & not hovered
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(3.0))
                            .when(!is_focused, |el| {
                                el.opacity(0.0).group_hover(pane_group, |s| s.opacity(1.0))
                            })
                            .child(pane_icon_btn(
                                format!("split-h-{bid}"),
                                icon_split_right(t.text_dim),
                                lang.pick("Split Pane Right", "向右分屏"),
                                sc_split_h,
                                t,
                                true,
                                cx.listener(move |this, _, _, _| {
                                    this.backend.send(HostCommand::SplitBlock {
                                        host_id: hid_split_h.clone(),
                                        session_id: sid_split_h.clone(),
                                        anchor_block_id: bid_split_h.clone(),
                                        direction: "horizontal".into(),
                                    });
                                }),
                            ))
                            .child(pane_icon_btn(
                                format!("split-v-{bid}"),
                                icon_split_down(t.text_dim),
                                lang.pick("Split Pane Down", "向下分屏"),
                                sc_split_v,
                                t,
                                true,
                                cx.listener(move |this, _, _, _| {
                                    this.backend.send(HostCommand::SplitBlock {
                                        host_id: hid_split_v.clone(),
                                        session_id: sid_split_v.clone(),
                                        anchor_block_id: bid_split_v.clone(),
                                        direction: "vertical".into(),
                                    });
                                }),
                            ))
                            .child(pane_icon_btn(
                                format!("zoom-{bid}"),
                                icon_zoom(is_zoomed, if can_zoom { t.text_dim } else { t.text_faint }),
                                if !can_zoom {
                                    lang.pick("Zoom (split into multiple panes first)", "最大化（需先分屏）")
                                } else if is_zoomed {
                                    lang.pick("Restore Pane", "还原窗格")
                                } else {
                                    lang.pick("Zoom Pane", "最大化窗格")
                                },
                                if can_zoom { sc_zoom } else { None },
                                t,
                                can_zoom,
                                cx.listener(move |this, _, _, cx| {
                                    this.zoom_anim_gen = this.zoom_anim_gen.wrapping_add(1);
                                    this.backend.send(HostCommand::ZoomBlock {
                                        host_id: hid_zoom.clone(),
                                        session_id: sid_zoom.clone(),
                                        block_id: bid_zoom.clone(),
                                    });
                                    cx.notify();
                                }),
                            ))
                            .child(pane_icon_btn(
                                format!("close-{bid}"),
                                icon_close(t.text_dim, 13.5),
                                lang.pick("Close Pane", "关闭窗格"),
                                sc_close_pane,
                                t,
                                true,
                                cx.listener(move |this, _, _, cx| {
                                    this.close_block_animated(
                                        hid_close.clone(),
                                        sid_close.clone(),
                                        bid_close.clone(),
                                        cx,
                                    );
                                }),
                            )),
                    ),
            )
            // Live libghostty-vt GPU terminal canvas (seamless continuation of parent card's rounded pane_bg)
            .child(div().flex_1().w_full().pb(px(6.0)).overflow_hidden().child(terminal_entity));

        if is_closing_pane {
            div()
                .size_full()
                .child(card)
                .with_animation(
                    SharedString::from(format!("pane-out-{bid}")),
                    Animation::new(Duration::from_millis(130)).with_easing(ease_out_quint()),
                    |el, d| el.p(px(10.0 * d)).opacity(1.0 - d),
                )
                .into_any_element()
        } else if is_entering_pane {
            div()
                .size_full()
                .child(card)
                .with_animation(
                    SharedString::from(format!("pane-in-{bid}")),
                    Animation::new(Duration::from_millis(200)).with_easing(ease_out_quint()),
                    |el, d| el.p(px(10.0 * (1.0 - d))).opacity(0.25 + 0.75 * d),
                )
                .into_any_element()
        } else if let Some(seq) = moved_seq {
            div()
                .size_full()
                .child(card)
                .with_animation(
                    SharedString::from(format!("pane-move-{bid}-{seq}")),
                    Animation::new(Duration::from_millis(210)).with_easing(ease_out_quint()),
                    |el, d| el.p(px(8.0 * (1.0 - d))).opacity(0.6 + 0.4 * d),
                )
                .into_any_element()
        } else {
            card.into_any_element()
        }
    }

    // ---- Settings Modal (Appearance/Themes + Host Management) ----

    fn render_settings_modal(&self, tab: SettingsTab, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.theme;
        let lang = self.lang();
        let first_online_rex_host = self
            .snapshots
            .iter()
            .find(|h| h.status == ConnStatus::Online && h.config.backend == HostBackend::Rex)
            .map(|h| h.config.id.clone());
        let show_add_local_herdr = local_herdr_available()
            && !self.snapshots.iter().any(|h| {
                h.config.backend == HostBackend::HerdrCore && h.config.url.starts_with("local://")
            });

        let content: AnyElement = match tab {
            SettingsTab::Appearance => {
                let current_appearance = self.config.appearance.clone();
                let current_light_id = self.config.light_theme.clone();
                let current_dark_id = self.config.dark_theme.clone();
                let font_size = self.config.font_size;
                let current_font = self.config.font_family.clone();
                let current_lang = self.config.language.clone();

                let render_theme_card =
                    |th: Theme, active: bool, is_dark_slot: bool, t: Theme, cx: &mut Context<Self>| {
                        div()
                            .id(SharedString::from(format!("theme-card-{}", th.id)))
                            .w(px(142.0))
                            .p(px(8.0))
                            .rounded(px(10.0))
                            .bg(rgb(t.pane_bg))
                            .border_1()
                            .border_color(rgb(if active { t.accent } else { t.border }))
                            .cursor_pointer()
                            .flex()
                            .flex_col()
                            .gap(px(6.0))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if is_dark_slot {
                                    this.select_dark_theme(th, cx);
                                } else {
                                    this.select_light_theme(th, cx);
                                }
                            }))
                            .child(
                                div()
                                    .h(px(44.0))
                                    .w_full()
                                    .rounded(px(7.0))
                                    .bg(rgb(th.sidebar_bg))
                                    .border_1()
                                    .border_color(rgb(th.border_subtle))
                                    .p(px(4.0))
                                    .flex()
                                    .gap(px(4.0))
                                    .child(
                                        div()
                                            .w(px(30.0))
                                            .h_full()
                                            .flex()
                                            .flex_col()
                                            .gap(px(3.0))
                                            .child(div().h(px(6.0)).w_full().rounded(px(3.0)).bg(rgb(th.sidebar_active)))
                                            .child(div().h(px(5.0)).w(px(22.0)).rounded(px(2.0)).bg(rgb(th.sidebar_hover))),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .h_full()
                                            .rounded(px(5.0))
                                            .bg(rgb(th.pane_bg))
                                            .p(px(4.0))
                                            .flex()
                                            .flex_col()
                                            .gap(px(3.0))
                                            .child(div().h(px(4.0)).w(px(46.0)).rounded(px(2.0)).bg(rgb(th.accent)))
                                            .child(div().h(px(4.0)).w(px(64.0)).rounded(px(2.0)).bg(rgb(th.text_dim))),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .child(
                                        div()
                                            .text_size(px(11.5))
                                            .font_weight(if active { FontWeight::SEMIBOLD } else { FontWeight::NORMAL })
                                            .text_color(rgb(t.text))
                                            .child(th.name),
                                    )
                                    .when(active, |el| {
                                        el.child(div().text_size(px(11.0)).text_color(rgb(t.accent)).child("✓"))
                                    }),
                            )
                    };

                div()
                    .id("settings-appearance-scroll")
                    .flex_1()
                    .min_w(px(0.0))
                    .overflow_y_scroll()
                    .overflow_x_hidden()
                    .p(px(20.0))
                    .flex()
                    .flex_col()
                    .gap(px(16.0))
                    // Appearance mode selector (Auto / Light / Dark)
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .flex_col()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .text_size(px(13.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(t.text))
                                    .child(lang.pick("Appearance", "外观模式")),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .gap(px(6.0))
                                    .children(
                                        [
                                            ("auto", lang.pick("Auto (System)", "跟随系统")),
                                            ("light", lang.pick("☀  Light", "☀  浅色")),
                                            ("dark", lang.pick("☾  Dark", "☾  深色")),
                                        ]
                                        .into_iter()
                                        .map(|(mode, label)| {
                                            let active = current_appearance == mode;
                                            div()
                                                .id(SharedString::from(format!("appear-{mode}")))
                                                .px(px(11.0))
                                                .py(px(6.0))
                                                .rounded(px(8.0))
                                                .bg(rgb(if active { t.sidebar_active } else { t.pane_bg }))
                                                .border_1()
                                                .border_color(rgb(if active { t.accent } else { t.border_subtle }))
                                                .text_size(px(12.0))
                                                .text_color(rgb(if active { t.text } else { t.text_dim }))
                                                .cursor_pointer()
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    this.select_appearance(mode, cx);
                                                }))
                                                .child(label)
                                        }),
                                    ),
                            ),
                    )
                    // Separate Light Theme picker
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .flex_col()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.0))
                                    .child(
                                        div()
                                            .text_size(px(13.0))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(t.text))
                                            .child(lang.pick("Light Theme", "浅色主题")),
                                    )
                                    .when(!self.theme.dark, |el| {
                                        el.child(
                                            div()
                                                .px(px(6.0))
                                                .py(px(1.0))
                                                .rounded(px(99.0))
                                                .bg(rgba(t.accent_soft))
                                                .text_size(px(10.0))
                                                .text_color(rgb(t.accent))
                                                .child(lang.pick("Active", "当前使用")),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .gap(px(10.0))
                                    .children(Theme::LIGHT_THEMES.iter().copied().map(|th| {
                                        render_theme_card(th, th.id == current_light_id, false, t, cx)
                                    })),
                            ),
                    )
                    // Separate Dark Theme picker
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .flex_col()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.0))
                                    .child(
                                        div()
                                            .text_size(px(13.0))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(t.text))
                                            .child(lang.pick("Dark Theme", "深色主题")),
                                    )
                                    .when(self.theme.dark, |el| {
                                        el.child(
                                            div()
                                                .px(px(6.0))
                                                .py(px(1.0))
                                                .rounded(px(99.0))
                                                .bg(rgba(t.accent_soft))
                                                .text_size(px(10.0))
                                                .text_color(rgb(t.accent))
                                                .child(lang.pick("Active", "当前使用")),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .gap(px(10.0))
                                    .children(Theme::DARK_THEMES.iter().copied().map(|th| {
                                        render_theme_card(th, th.id == current_dark_id, true, t, cx)
                                    })),
                            ),
                    )
                    // Language selector
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .flex_col()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .text_size(px(13.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(t.text))
                                    .child(lang.pick("Language", "语言")),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .gap(px(6.0))
                                    .children(
                                        [
                                            ("auto", lang.pick("Auto (System)", "跟随系统")),
                                            ("en", "English"),
                                            ("zh", "简体中文"),
                                        ]
                                        .into_iter()
                                        .map(|(code, label)| {
                                            let active = current_lang == code;
                                            div()
                                                .id(SharedString::from(format!("lang-{code}")))
                                                .px(px(11.0))
                                                .py(px(6.0))
                                                .rounded(px(8.0))
                                                .bg(rgb(if active { t.sidebar_active } else { t.pane_bg }))
                                                .border_1()
                                                .border_color(rgb(if active { t.accent } else { t.border_subtle }))
                                                .text_size(px(12.0))
                                                .text_color(rgb(if active { t.text } else { t.text_dim }))
                                                .cursor_pointer()
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    this.select_language(code, cx);
                                                }))
                                                .child(label)
                                        }),
                                    ),
                            ),
                    )
                    // Font size stepper
                    .child(
                        div()
                            .w_full()
                            .p(px(12.0))
                            .rounded(px(10.0))
                            .bg(rgb(t.pane_bg))
                            .border_1()
                            .border_color(rgb(t.border_subtle))
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .child(div().text_size(px(12.5)).font_weight(FontWeight::MEDIUM).text_color(rgb(t.text)).child(lang.pick("Font size", "字体大小")))
                                    .child(div().text_size(px(11.0)).text_color(rgb(t.text_dim)).child(lang.pick("Use ⌘+ / ⌘- anytime to zoom", "随时可用 ⌘+ / ⌘- 缩放"))),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.0))
                                    .child(
                                        div()
                                            .id("font-dec")
                                            .w(px(28.0))
                                            .h(px(26.0))
                                            .rounded(px(7.0))
                                            .bg(rgb(t.sidebar_hover))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .text_color(rgb(t.text))
                                            .cursor_pointer()
                                            .on_click(cx.listener(|this, _, _, cx| this.step_font_size(-1.0, cx)))
                                            .child("−"),
                                    )
                                    .child(
                                        div()
                                            .w(px(44.0))
                                            .flex()
                                            .justify_center()
                                            .text_size(px(12.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(rgb(t.text))
                                            .child(format!("{} px", font_size.round() as i32)),
                                    )
                                    .child(
                                        div()
                                            .id("font-inc")
                                            .w(px(28.0))
                                            .h(px(26.0))
                                            .rounded(px(7.0))
                                            .bg(rgb(t.sidebar_hover))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .text_color(rgb(t.text))
                                            .cursor_pointer()
                                            .on_click(cx.listener(|this, _, _, cx| this.step_font_size(1.0, cx)))
                                            .child("+"),
                                    ),
                            ),
                    )
                    // Font family pills
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .flex_col()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .text_size(px(13.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(t.text))
                                    .child(lang.pick("Terminal Font", "终端字体")),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .gap(px(6.0))
                                    .children(FONT_CHOICES.iter().copied().map(|fam| {
                                        let active = current_font == fam;
                                        div()
                                            .id(SharedString::from(format!("font-{fam}")))
                                            .px(px(11.0))
                                            .py(px(6.0))
                                            .rounded(px(8.0))
                                            .bg(rgb(if active { t.sidebar_active } else { t.pane_bg }))
                                            .border_1()
                                            .border_color(rgb(if active { t.accent } else { t.border_subtle }))
                                            .text_size(px(12.0))
                                            .text_color(rgb(if active { t.text } else { t.text_dim }))
                                            .cursor_pointer()
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.select_font_family(fam, cx);
                                            }))
                                            .child(fam)
                                    })),
                            ),
                    )
                    .into_any_element()
            }
            SettingsTab::Hosts => {
                let snaps = self.snapshots.clone();
                let host_count = snaps.len();
                let editing_id = self.editing_host_id.clone();
                let popup_open = self.add_host_popup.is_some();

                div()
                    .id("settings-hosts-scroll")
                    .flex_1()
                    .min_w(px(0.0))
                    .overflow_y_scroll()
                    .overflow_x_hidden()
                    .p(px(20.0))
                    .flex()
                    .flex_col()
                    .gap(px(12.0))
                    // Dedicated Connected / Configured Hosts header with single "+ Add ▾" popup trigger
                    .child(
                        div()
                            .w_full()
                            .min_w(px(0.0))
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(7.0))
                                    .child(
                                        div()
                                            .text_size(px(13.5))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(t.text))
                                            .child(lang.pick("Hosts", "主机列表")),
                                    )
                                    .child(
                                        div()
                                            .px(px(6.0))
                                            .py(px(1.0))
                                            .rounded(px(99.0))
                                            .bg(rgb(t.sidebar_hover))
                                            .text_size(px(10.5))
                                            .text_color(rgb(t.text_dim))
                                            .child(format!("{host_count}")),
                                    ),
                            )
                            .child(
                                div()
                                    .id("hosts-add-menu-btn")
                                    .flex_shrink_0()
                                    .h(px(28.0))
                                    .px(px(11.0))
                                    .rounded(px(8.0))
                                    .bg(rgb(if popup_open { t.sidebar_active } else { t.accent }))
                                    .flex()
                                    .items_center()
                                    .gap(px(5.0))
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(if popup_open { t.text } else { 0xFFFFFF }))
                                    .cursor_pointer()
                                    .tooltip(hover_tooltip(
                                        lang.pick(
                                            "Add host manually or discover remotes",
                                            "手动添加主机或发现远端主机",
                                        ),
                                        None,
                                        t,
                                    ))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        if this.add_host_popup.is_some() {
                                            this.add_host_popup = None;
                                            cx.notify();
                                        } else {
                                            this.open_add_host_popup(AddHostPopupTab::Manual, None, cx);
                                        }
                                    }))
                                    .child(icon_plus(
                                        if popup_open { t.text } else { 0xFFFFFF },
                                        13.0,
                                    ))
                                    .child(lang.pick("Add ▾", "添加 ▾")),
                            ),
                    )
                    .child(
                        div()
                            .w_full()
                            .text_size(px(11.0))
                            .text_color(rgb(t.text_faint))
                            .child(lang.pick(
                                "Drag or use ↑↓ to reorder · Edit name, address, backend & SSH jump · Delete anytime",
                                "拖拽或点击 ↑↓ 调整顺序 · 点击编辑修改名称、地址、后端或跳板机 · 支持随时删除",
                            )),
                    )
                    // Dedicated Configured Hosts section card
                    .child(
                        div()
                            .w_full()
                            .min_w(px(0.0))
                            .overflow_hidden()
                            .rounded(px(10.0))
                            .bg(rgb(t.pane_bg))
                            .border_1()
                            .border_color(rgb(t.border_subtle))
                            .flex()
                            .flex_col()
                            .children(snaps.into_iter().enumerate().map(|(i, h)| {
                                let hid_drag = h.config.id.clone();
                                let hid_chk = h.config.id.clone();
                                let hid_up = h.config.id.clone();
                                let hid_dn = h.config.id.clone();
                                let hid_disc = h.config.id.clone();
                                let hid_re = h.config.id.clone();
                                let hid_rm = h.config.id.clone();
                                let cfg_edit = h.config.clone();
                                let is_editing = editing_id.as_deref() == Some(h.config.id.as_str());
                                let is_hc = h.config.backend == HostBackend::HerdrCore;
                                let is_online = h.status == ConnStatus::Online;
                                let can_up = i > 0;
                                let can_dn = i + 1 < host_count;
                                let dot_color = match h.status {
                                    ConnStatus::Online => t.online,
                                    ConnStatus::Connecting => t.text_faint,
                                    ConnStatus::Offline => t.blocked,
                                };
                                let drag_payload = DragHost {
                                    host_id: hid_drag.clone(),
                                    label: h.config.label.clone(),
                                };
                                let subtitle_drag = lang.pick("Drop onto another host to reorder", "拖放到其他主机以调整顺序");

                                div()
                                    .w_full()
                                    .min_w(px(0.0))
                                    .when(i > 0, |el| el.border_t_1().border_color(rgb(t.border_subtle)))
                                    .flex()
                                    .flex_col()
                                    .child(
                                        div()
                                            .id(SharedString::from(format!("host-row-{hid_drag}")))
                                            .w_full()
                                            .min_w(px(0.0))
                                            .px(px(12.0))
                                            .py(px(9.0))
                                            .when(is_editing, |el| el.bg(rgba(t.accent_soft)))
                                            .flex()
                                            .items_center()
                                            .gap(px(8.0))
                                            .cursor_grab()
                                            .on_drag(drag_payload, move |drag, _, _, cx| {
                                                cx.new(|_| DragGhostView {
                                                    title: drag.label.clone().into(),
                                                    subtitle: subtitle_drag.into(),
                                                    program: None,
                                                    theme: t,
                                                })
                                            })
                                            .drag_over::<DragHost>(move |style, drag, _, _| {
                                                if drag.host_id != hid_chk {
                                                    style.border_t_2().border_color(rgb(t.accent))
                                                } else {
                                                    style
                                                }
                                            })
                                            .on_drop(cx.listener(move |this, drag: &DragHost, _, _| {
                                                if drag.host_id != hid_drag {
                                                    this.backend.send(HostCommand::MoveHost {
                                                        host_id: drag.host_id.clone(),
                                                        to_index: i,
                                                    });
                                                }
                                            }))
                                            .child(div().w(px(7.0)).h(px(7.0)).flex_shrink_0().rounded(px(99.0)).bg(rgb(dot_color)))
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w(px(0.0))
                                                    .overflow_hidden()
                                                    .flex()
                                                    .flex_col()
                                                    .child(
                                                        div()
                                                            .w_full()
                                                            .min_w(px(0.0))
                                                            .flex()
                                                            .items_center()
                                                            .gap(px(6.0))
                                                            .child(
                                                                div()
                                                                    .text_size(px(12.5))
                                                                    .font_weight(FontWeight::MEDIUM)
                                                                    .text_color(rgb(t.text))
                                                                    .truncate()
                                                                    .child(h.config.label.clone()),
                                                            )
                                                            .child(
                                                                div()
                                                                    .flex_shrink_0()
                                                                    .px(px(5.0))
                                                                    .py(px(1.0))
                                                                    .rounded(px(4.0))
                                                                    .bg(rgb(t.sidebar_hover))
                                                                    .text_size(px(9.5))
                                                                    .text_color(rgb(if is_hc { t.accent } else { t.text_faint }))
                                                                    .child(if is_hc { "herdr-core" } else { "rex" }),
                                                            )
                                                            .when_some(h.config.jump_host.clone(), |el, j| {
                                                                el.child(
                                                                    div()
                                                                        .flex_shrink_0()
                                                                        .max_w(px(120.0))
                                                                        .px(px(5.0))
                                                                        .py(px(1.0))
                                                                        .rounded(px(4.0))
                                                                        .bg(rgba(t.accent_soft))
                                                                        .text_size(px(9.5))
                                                                        .text_color(rgb(t.accent))
                                                                        .truncate()
                                                                        .child(format!("via {j}")),
                                                                )
                                                            }),
                                                    )
                                                    .child(
                                                        div()
                                                            .w_full()
                                                            .text_size(px(11.0))
                                                            .text_color(rgb(t.text_dim))
                                                            .truncate()
                                                            .child(h.config.url.clone()),
                                                    )
                                                    .when_some(
                                                        h.error.filter(|_| h.status != ConnStatus::Online),
                                                        |el, err| {
                                                            el.child(
                                                                div()
                                                                    .w_full()
                                                                    .text_size(px(10.5))
                                                                    .text_color(rgb(t.error))
                                                                    .truncate()
                                                                    .child(err),
                                                            )
                                                        },
                                                    ),
                                            )
                                            // Reorder up/down + Edit + Discover + Reconnect + Delete (uniform SVG icons + tooltips)
                                            .child(
                                                div()
                                                    .flex_shrink_0()
                                                    .flex()
                                                    .items_center()
                                                    .gap(px(2.0))
                                                    .child(
                                                        div()
                                                            .id(SharedString::from(format!("host-up-{hid_up}")))
                                                            .w(px(22.0))
                                                            .h(px(22.0))
                                                            .rounded(px(6.0))
                                                            .flex()
                                                            .items_center()
                                                            .justify_center()
                                                            .tooltip(hover_tooltip(lang.pick("Move Up", "上移"), None, t))
                                                            .when(can_up, |el| {
                                                                el.cursor_pointer()
                                                                    .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                                                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                                                    .on_click(cx.listener(move |this, _, _, _| {
                                                                        this.backend.send(HostCommand::MoveHost {
                                                                            host_id: hid_up.clone(),
                                                                            to_index: i.saturating_sub(1),
                                                                        });
                                                                    }))
                                                            })
                                                            .when(!can_up, |el| el.opacity(0.28))
                                                            .child(icon_arrow_up(t.text_dim, 13.0)),
                                                    )
                                                    .child(
                                                        div()
                                                            .id(SharedString::from(format!("host-dn-{hid_dn}")))
                                                            .w(px(22.0))
                                                            .h(px(22.0))
                                                            .rounded(px(6.0))
                                                            .flex()
                                                            .items_center()
                                                            .justify_center()
                                                            .tooltip(hover_tooltip(lang.pick("Move Down", "下移"), None, t))
                                                            .when(can_dn, |el| {
                                                                el.cursor_pointer()
                                                                    .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                                                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                                                    .on_click(cx.listener(move |this, _, _, _| {
                                                                        this.backend.send(HostCommand::MoveHost {
                                                                            host_id: hid_dn.clone(),
                                                                            to_index: i + 1,
                                                                        });
                                                                    }))
                                                            })
                                                            .when(!can_dn, |el| el.opacity(0.28))
                                                            .child(icon_arrow_down(t.text_dim, 13.0)),
                                                    )
                                                    .child(
                                                        div()
                                                            .id(SharedString::from(format!("host-edit-{}", cfg_edit.id)))
                                                            .w(px(24.0))
                                                            .h(px(24.0))
                                                            .rounded(px(6.0))
                                                            .flex()
                                                            .items_center()
                                                            .justify_center()
                                                            .when(is_editing, |el| el.bg(rgb(t.sidebar_active)))
                                                            .cursor_pointer()
                                                            .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                                            .tooltip(hover_tooltip(
                                                                lang.pick("Edit Host", "编辑主机"),
                                                                None,
                                                                t,
                                                            ))
                                                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                                if this.editing_host_id.as_deref() == Some(cfg_edit.id.as_str()) {
                                                                    this.editing_host_id = None;
                                                                    this.add_host_error = None;
                                                                    cx.notify();
                                                                } else {
                                                                    this.start_edit_host(&cfg_edit, cx);
                                                                }
                                                            }))
                                                            .child(icon_edit(if is_editing { t.accent } else { t.text_dim }, 13.0)),
                                                    )
                                                    .when(is_online, |el| {
                                                        el.child(
                                                            div()
                                                                .id(SharedString::from(format!("host-disc-{hid_disc}")))
                                                                .w(px(24.0))
                                                                .h(px(24.0))
                                                                .rounded(px(6.0))
                                                                .flex()
                                                                .items_center()
                                                                .justify_center()
                                                                .cursor_pointer()
                                                                .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                                                .tooltip(hover_tooltip(
                                                                    lang.pick("Discover Remotes from This Host", "从此主机发现更多远端"),
                                                                    None,
                                                                    t,
                                                                ))
                                                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                                    this.open_add_host_popup(
                                                                        AddHostPopupTab::Discover,
                                                                        Some(hid_disc.clone()),
                                                                        cx,
                                                                    );
                                                                }))
                                                                .child(icon_search(t.text_dim, 13.0)),
                                                        )
                                                    })
                                                    .child(
                                                        div()
                                                            .id(SharedString::from(format!("host-recon-{hid_re}")))
                                                            .w(px(24.0))
                                                            .h(px(24.0))
                                                            .rounded(px(6.0))
                                                            .flex()
                                                            .items_center()
                                                            .justify_center()
                                                            .cursor_pointer()
                                                            .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                                            .tooltip(hover_tooltip(
                                                                lang.pick("Reconnect", "重新连接"),
                                                                None,
                                                                t,
                                                            ))
                                                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                                            .on_click(cx.listener(move |this, _, _, _| {
                                                                this.backend.send(HostCommand::Reconnect {
                                                                    host_id: hid_re.clone(),
                                                                });
                                                            }))
                                                            .child(icon_refresh(t.text_dim, 13.0)),
                                                    )
                                                    .child(
                                                        div()
                                                            .id(SharedString::from(format!("host-del-{hid_rm}")))
                                                            .w(px(24.0))
                                                            .h(px(24.0))
                                                            .rounded(px(6.0))
                                                            .flex()
                                                            .items_center()
                                                            .justify_center()
                                                            .cursor_pointer()
                                                            .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                                            .tooltip(hover_tooltip(
                                                                lang.pick("Delete Host", "删除主机"),
                                                                None,
                                                                t,
                                                            ))
                                                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                                if this.editing_host_id.as_deref() == Some(hid_rm.as_str()) {
                                                                    this.editing_host_id = None;
                                                                }
                                                                this.backend.send(HostCommand::RemoveHost {
                                                                    host_id: hid_rm.clone(),
                                                                });
                                                                cx.notify();
                                                            }))
                                                            .child(icon_close(t.text_dim, 13.0)),
                                                    ),
                                            ),
                                    )
                                    // Inline Edit Host panel when editing this host
                                    .when(is_editing, |el| {
                                        el.child(
                                            div()
                                                .w_full()
                                                .min_w(px(0.0))
                                                .px(px(12.0))
                                                .py(px(10.0))
                                                .bg(rgb(t.sidebar_bg))
                                                .border_t_1()
                                                .border_color(rgb(t.border_subtle))
                                                .child(self.render_host_form_fields(true, cx)),
                                        )
                                    })
                            })),
                    )
                    .into_any_element()
            }
        };

        div()
            .id("settings-backdrop")
            .absolute()
            .inset_0()
            .bg(rgba(0x00000077))
            .flex()
            .items_center()
            .justify_center()
            .track_focus(&self.modal_focus)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.settings_open = None;
                    this.add_host_popup = None;
                    this.editing_host_id = None;
                    this.add_host_error = None;
                    cx.notify();
                }),
            )
            .child(
                div()
                    .relative()
                    .w(px(680.0))
                    .max_w(px(680.0))
                    .h(px(520.0))
                    .rounded(px(14.0))
                    .bg(rgb(t.sidebar_bg))
                    .border_1()
                    .border_color(rgb(t.border))
                    .shadow_lg()
                    .flex()
                    .flex_row()
                    .overflow_hidden()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    // Left settings navigation rail (macOS / Rex Settings style)
                    .child(
                        div()
                            .w(px(156.0))
                            .flex_shrink_0()
                            .h_full()
                            .p(px(12.0))
                            .border_r_1()
                            .border_color(rgb(t.border_subtle))
                            .flex()
                            .flex_col()
                            .gap(px(4.0))
                            .child(
                                div()
                                    .px(px(8.0))
                                    .py(px(6.0))
                                    .text_size(px(14.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(t.text))
                                    .child(lang.pick("Settings", "设置")),
                            )
                            .child(settings_nav_item(
                                "nav-appearance",
                                lang.pick("☀  Appearance", "☀  外观"),
                                tab == SettingsTab::Appearance,
                                t,
                                cx.listener(|this, _, _, cx| {
                                    this.settings_open = Some(SettingsTab::Appearance);
                                    this.add_host_popup = None;
                                    this.editing_host_id = None;
                                    cx.notify();
                                }),
                            ))
                            .child(settings_nav_item(
                                "nav-hosts",
                                lang.pick("◎  Hosts", "◎  主机"),
                                tab == SettingsTab::Hosts,
                                t,
                                cx.listener(|this, _, _, cx| {
                                    this.settings_open = Some(SettingsTab::Hosts);
                                    this.add_host_popup = None;
                                    cx.notify();
                                }),
                            ))
                            .child(div().flex_1())
                            .child(
                                div()
                                    .id("settings-close")
                                    .px(px(10.0))
                                    .py(px(6.0))
                                    .rounded(px(8.0))
                                    .text_size(px(12.0))
                                    .text_color(rgb(t.text_dim))
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(rgb(t.sidebar_hover)).text_color(rgb(t.text)))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.settings_open = None;
                                        this.add_host_popup = None;
                                        this.editing_host_id = None;
                                        cx.notify();
                                    }))
                                    .child(lang.pick("Done", "完成")),
                            ),
                    )
                    // Right settings body
                    .child(content)
                    // Floating "+ Add ▾" popup menu (Manual Add + Discover Remotes + Quick Actions)
                    .when_some(self.add_host_popup, |el, popup_tab| {
                        el.child(self.render_add_host_popup(
                            popup_tab,
                            show_add_local_herdr,
                            first_online_rex_host,
                            cx,
                        ))
                    }),
            )
    }

    /// Reusable compact host editor form (used both for inline Edit Host and inside the "+ Add ▾" popup).
    fn render_host_form_fields(&self, is_edit: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.theme;
        let lang = self.lang();
        let addr_active = self.add_host_focus_field == 0;
        let lbl_active = self.add_host_focus_field == 1;
        let jump_active = self.add_host_focus_field == 2;
        let add_backend = self.add_host_backend;

        div()
            .w_full()
            .min_w(px(0.0))
            .flex()
            .flex_col()
            .gap(px(8.0))
            // Backend protocol toggle
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        div()
                            .text_size(px(11.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(t.text_dim))
                            .child(lang.pick("Backend", "后端类型")),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(3.0))
                            .p(px(2.0))
                            .rounded(px(8.0))
                            .bg(rgb(t.pane_bg))
                            .border_1()
                            .border_color(rgb(t.border_subtle))
                            .children(
                                [
                                    (HostBackend::Rex, "Rex"),
                                    (HostBackend::HerdrCore, "herdr-core"),
                                ]
                                .into_iter()
                                .map(|(bk, lbl)| {
                                    let active = add_backend == bk;
                                    div()
                                        .id(SharedString::from(format!("form-bk-{is_edit}-{lbl}")))
                                        .px(px(9.0))
                                        .py(px(3.0))
                                        .rounded(px(6.0))
                                        .bg(rgb(if active { t.sidebar_active } else { t.pane_bg }))
                                        .text_size(px(11.0))
                                        .font_weight(if active { FontWeight::SEMIBOLD } else { FontWeight::NORMAL })
                                        .text_color(rgb(if active { t.text } else { t.text_dim }))
                                        .cursor_pointer()
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.add_host_backend = bk;
                                            this.add_host_error = None;
                                            cx.notify();
                                        }))
                                        .child(lbl)
                                }),
                            ),
                    ),
            )
            // Name / Label field
            .child(
                div()
                    .id(SharedString::from(format!("field-label-{is_edit}")))
                    .w_full()
                    .min_w(px(0.0))
                    .overflow_hidden()
                    .h(px(30.0))
                    .px(px(10.0))
                    .rounded(px(7.0))
                    .bg(rgb(t.pane_bg))
                    .border_1()
                    .border_color(rgb(if lbl_active { t.accent } else { t.border }))
                    .flex()
                    .items_center()
                    .text_size(px(12.0))
                    .text_color(rgb(if self.add_host_label.is_empty() { t.text_faint } else { t.text }))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.add_host_focus_field = 1;
                        cx.notify();
                    }))
                    .child(
                        div()
                            .w_full()
                            .truncate()
                            .child(if self.add_host_label.is_empty() {
                                let ph = lang.pick("Name (optional)", "名称（可选）");
                                if lbl_active { format!("▎{ph}") } else { ph.to_string() }
                            } else if lbl_active {
                                format!("{}▎", self.add_host_label)
                            } else {
                                self.add_host_label.clone()
                            }),
                    ),
            )
            // Address / URL field
            .child(
                div()
                    .id(SharedString::from(format!("field-addr-{is_edit}")))
                    .w_full()
                    .min_w(px(0.0))
                    .overflow_hidden()
                    .h(px(30.0))
                    .px(px(10.0))
                    .rounded(px(7.0))
                    .bg(rgb(t.pane_bg))
                    .border_1()
                    .border_color(rgb(if addr_active { t.accent } else { t.border }))
                    .flex()
                    .items_center()
                    .text_size(px(12.0))
                    .text_color(rgb(if self.add_host_address.is_empty() { t.text_faint } else { t.text }))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.add_host_focus_field = 0;
                        cx.notify();
                    }))
                    .child(
                        div()
                            .w_full()
                            .truncate()
                            .child(if self.add_host_address.is_empty() {
                                let ph = if add_backend == HostBackend::HerdrCore {
                                    lang.pick("ssh://user@host, alias, or local://", "ssh://user@host、SSH 别名或 local://")
                                } else {
                                    lang.pick("ssh://user@host, Tailscale, HTTP, or local://", "ssh://user@host、Tailscale、HTTP 或 local://")
                                };
                                if addr_active { format!("▎{ph}") } else { ph.to_string() }
                            } else if addr_active {
                                format!("{}▎", self.add_host_address)
                            } else {
                                self.add_host_address.clone()
                            }),
                    ),
            )
            // Optional SSH Jump host (-J) field
            .child(
                div()
                    .id(SharedString::from(format!("field-jump-{is_edit}")))
                    .w_full()
                    .min_w(px(0.0))
                    .overflow_hidden()
                    .h(px(30.0))
                    .px(px(10.0))
                    .rounded(px(7.0))
                    .bg(rgb(t.pane_bg))
                    .border_1()
                    .border_color(rgb(if jump_active { t.accent } else { t.border }))
                    .flex()
                    .items_center()
                    .text_size(px(12.0))
                    .text_color(rgb(if self.add_host_jump.is_empty() { t.text_faint } else { t.text }))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.add_host_focus_field = 2;
                        cx.notify();
                    }))
                    .child(
                        div()
                            .w_full()
                            .truncate()
                            .child(if self.add_host_jump.is_empty() {
                                let ph = lang.pick(
                                    "SSH Jump host (optional, e.g. user@bastion or hop1,hop2)",
                                    "SSH 跳板机（可选，如 user@bastion 或 hop1,hop2）",
                                );
                                if jump_active { format!("▎{ph}") } else { ph.to_string() }
                            } else if jump_active {
                                format!("{}▎", self.add_host_jump)
                            } else {
                                self.add_host_jump.clone()
                            }),
                    ),
            )
            .when_some(self.add_host_error.clone(), |el, err| {
                el.child(div().w_full().text_size(px(11.0)).text_color(rgb(t.error)).child(err))
            })
            // Cancel & Save / Add buttons
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap(px(6.0))
                    .child(
                        div()
                            .id(SharedString::from(format!("form-cancel-{is_edit}")))
                            .h(px(28.0))
                            .px(px(11.0))
                            .rounded(px(7.0))
                            .bg(rgb(t.sidebar_hover))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(11.5))
                            .text_color(rgb(t.text_dim))
                            .cursor_pointer()
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if is_edit {
                                    this.editing_host_id = None;
                                } else {
                                    this.add_host_popup = None;
                                }
                                this.add_host_error = None;
                                cx.notify();
                            }))
                            .child(lang.pick("Cancel", "取消")),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("form-submit-{is_edit}")))
                            .h(px(28.0))
                            .px(px(14.0))
                            .rounded(px(7.0))
                            .bg(rgb(t.accent))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(11.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(0xFFFFFF))
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _, _, cx| this.submit_add_host(cx)))
                            .child(if is_edit {
                                lang.pick("Save", "保存")
                            } else {
                                lang.pick("Add Host", "添加主机")
                            }),
                    ),
            )
    }

    /// Floating "+ Add ▾" popup menu inside Settings -> Hosts (Manual Add + Quick Actions + Discover Remotes).
    fn render_add_host_popup(
        &self,
        popup_tab: AddHostPopupTab,
        show_add_local_herdr: bool,
        first_online_rex_host: Option<String>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let t = self.theme;
        let lang = self.lang();
        let snaps = self.snapshots.clone();
        let discovered = self.backend.discovered_remotes();
        let discovering = self.backend.is_discovering();

        div()
            .id("add-host-popup-backdrop")
            .absolute()
            .inset_0()
            .bg(rgba(0x00000044))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.add_host_popup = None;
                    this.add_host_error = None;
                    cx.notify();
                }),
            )
            .child(
                div()
                    .absolute()
                    .top(px(54.0))
                    .right(px(20.0))
                    .w(px(444.0))
                    .max_h(px(430.0))
                    .rounded(px(12.0))
                    .bg(rgb(t.sidebar_bg))
                    .border_1()
                    .border_color(rgb(t.border))
                    .shadow_lg()
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    // Popup header tabs: Manual Add | Discover Remotes
                    .child(
                        div()
                            .px(px(12.0))
                            .py(px(10.0))
                            .border_b_1()
                            .border_color(rgb(t.border_subtle))
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(4.0))
                                    .p(px(2.0))
                                    .rounded(px(8.0))
                                    .bg(rgb(t.pane_bg))
                                    .border_1()
                                    .border_color(rgb(t.border_subtle))
                                    .child(
                                        div()
                                            .id("popup-tab-manual")
                                            .px(px(10.0))
                                            .py(px(4.0))
                                            .rounded(px(6.0))
                                            .bg(rgb(if popup_tab == AddHostPopupTab::Manual {
                                                t.sidebar_active
                                            } else {
                                                t.pane_bg
                                            }))
                                            .text_size(px(11.5))
                                            .font_weight(if popup_tab == AddHostPopupTab::Manual {
                                                FontWeight::SEMIBOLD
                                            } else {
                                                FontWeight::NORMAL
                                            })
                                            .text_color(rgb(if popup_tab == AddHostPopupTab::Manual {
                                                t.text
                                            } else {
                                                t.text_dim
                                            }))
                                            .cursor_pointer()
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.add_host_popup = Some(AddHostPopupTab::Manual);
                                                this.add_host_focus_field = 0;
                                                cx.notify();
                                            }))
                                            .child(lang.pick("Manual Add", "手动添加")),
                                    )
                                    .child(
                                        div()
                                            .id("popup-tab-discover")
                                            .px(px(10.0))
                                            .py(px(4.0))
                                            .rounded(px(6.0))
                                            .bg(rgb(if popup_tab == AddHostPopupTab::Discover {
                                                t.sidebar_active
                                            } else {
                                                t.pane_bg
                                            }))
                                            .text_size(px(11.5))
                                            .font_weight(if popup_tab == AddHostPopupTab::Discover {
                                                FontWeight::SEMIBOLD
                                            } else {
                                                FontWeight::NORMAL
                                            })
                                            .text_color(rgb(if popup_tab == AddHostPopupTab::Discover {
                                                t.text
                                            } else {
                                                t.text_dim
                                            }))
                                            .cursor_pointer()
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.open_add_host_popup(AddHostPopupTab::Discover, None, cx);
                                            }))
                                            .child(lang.pick("Discover Remotes", "发现远端")),
                                    ),
                            )
                            .child(
                                div()
                                    .id("popup-close")
                                    .w(px(24.0))
                                    .h(px(24.0))
                                    .rounded(px(6.0))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                    .tooltip(hover_tooltip(lang.pick("Close", "关闭"), Some("Esc".into()), t))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.add_host_popup = None;
                                        this.add_host_error = None;
                                        cx.notify();
                                    }))
                                    .child(icon_close(t.text_dim, 13.0)),
                            ),
                    )
                    // Popup body
                    .child(match popup_tab {
                        AddHostPopupTab::Manual => div()
                            .p(px(14.0))
                            .flex()
                            .flex_col()
                            .gap(px(12.0))
                            // Quick add chips (Local herdr-core / Sync rex hosts)
                            .when(show_add_local_herdr || first_online_rex_host.is_some(), |el| {
                                el.child(
                                    div()
                                        .w_full()
                                        .flex()
                                        .flex_wrap()
                                        .items_center()
                                        .gap(px(6.0))
                                        .when(show_add_local_herdr, |e| {
                                            e.child(
                                                div()
                                                    .id("popup-add-local-herdr")
                                                    .px(px(9.0))
                                                    .py(px(4.5))
                                                    .rounded(px(7.0))
                                                    .bg(rgb(t.pane_bg))
                                                    .border_1()
                                                    .border_color(rgb(t.border_subtle))
                                                    .text_size(px(11.5))
                                                    .text_color(rgb(t.accent))
                                                    .cursor_pointer()
                                                    .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.backend.send(HostCommand::AddHost {
                                                            config: HostConfig::local_herdr_core(),
                                                        });
                                                        this.add_host_popup = None;
                                                        cx.notify();
                                                    }))
                                                    .child(lang.pick("+ Local herdr-core", "+ 本地 herdr-core")),
                                            )
                                        })
                                        .when_some(first_online_rex_host, |e, hid| {
                                            e.child(
                                                div()
                                                    .id("popup-sync-rex")
                                                    .px(px(9.0))
                                                    .py(px(4.5))
                                                    .rounded(px(7.0))
                                                    .bg(rgb(t.pane_bg))
                                                    .border_1()
                                                    .border_color(rgb(t.border_subtle))
                                                    .text_size(px(11.5))
                                                    .text_color(rgb(t.accent))
                                                    .cursor_pointer()
                                                    .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        this.backend.send(HostCommand::ImportHosts {
                                                            from_host_id: hid.clone(),
                                                        });
                                                        this.add_host_popup = None;
                                                        cx.notify();
                                                    }))
                                                    .child(lang.pick("Sync rex hosts", "同步 rex hosts")),
                                            )
                                        }),
                                )
                            })
                            .child(self.render_host_form_fields(false, cx))
                            .into_any_element(),
                        AddHostPopupTab::Discover => div()
                            .flex_1()
                            .min_h(px(220.0))
                            .flex()
                            .flex_col()
                            .overflow_hidden()
                            .child(
                                div()
                                    .px(px(12.0))
                                    .py(px(8.0))
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .child(
                                        div()
                                            .text_size(px(11.5))
                                            .text_color(rgb(t.text_dim))
                                            .child(if discovering {
                                                lang.pick("Scanning remote hosts & ~/.ssh/config…", "正在扫描远端主机与 ~/.ssh/config…").to_string()
                                            } else {
                                                format!(
                                                    "{} ({})",
                                                    lang.pick("Discovered Remotes", "发现的远端主机"),
                                                    discovered.len()
                                                )
                                            }),
                                    )
                                    .child(
                                        div()
                                            .id("popup-disc-refresh")
                                            .w(px(24.0))
                                            .h(px(24.0))
                                            .rounded(px(6.0))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .cursor_pointer()
                                            .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                            .tooltip(hover_tooltip(lang.pick("Rescan All", "重新扫描"), None, t))
                                            .on_click(cx.listener(|this, _, _, _| {
                                                this.backend.send(HostCommand::DiscoverRemotes {
                                                    from_host_id: None,
                                                });
                                            }))
                                            .child(icon_refresh(t.text_dim, 13.0)),
                                    ),
                            )
                            .child(
                                div()
                                    .id("popup-discover-scroll")
                                    .flex_1()
                                    .max_h(px(330.0))
                                    .overflow_y_scroll()
                                    .overflow_x_hidden()
                                    .px(px(10.0))
                                    .pb(px(10.0))
                                    .flex()
                                    .flex_col()
                                    .gap(px(4.0))
                                    .when(discovered.is_empty() && !discovering, |el| {
                                        el.child(
                                            div()
                                                .py(px(28.0))
                                                .flex()
                                                .justify_center()
                                                .text_size(px(12.0))
                                                .text_color(rgb(t.text_faint))
                                                .child(lang.pick("No remotes discovered", "未发现可添加的远端主机")),
                                        )
                                    })
                                    .children(discovered.into_iter().map(|rem| {
                                        let already_rex = snaps.iter().any(|h| {
                                            h.config.backend == HostBackend::Rex
                                                && h.config.url.eq_ignore_ascii_case(&rem.url)
                                                && h.config.jump_host == rem.jump_host
                                        });
                                        let already_hc = snaps.iter().any(|h| {
                                            h.config.backend == HostBackend::HerdrCore
                                                && h.config.url.eq_ignore_ascii_case(&rem.url)
                                                && h.config.jump_host == rem.jump_host
                                        });
                                        let already_default = if rem.backend == HostBackend::HerdrCore {
                                            already_hc
                                        } else {
                                            already_rex
                                        };
                                        let rem_rex = rem.clone();
                                        let rem_hc = rem.clone();
                                        let rem_single = rem.clone();
                                        let id_base = rem.id.clone();

                                        div()
                                            .w_full()
                                            .min_w(px(0.0))
                                            .px(px(10.0))
                                            .py(px(7.0))
                                            .rounded(px(8.0))
                                            .bg(rgb(t.pane_bg))
                                            .border_1()
                                            .border_color(rgb(t.border_subtle))
                                            .flex()
                                            .items_center()
                                            .gap(px(8.0))
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w(px(0.0))
                                                    .overflow_hidden()
                                                    .flex()
                                                    .flex_col()
                                                    .gap(px(1.5))
                                                    .child(
                                                        div()
                                                            .w_full()
                                                            .min_w(px(0.0))
                                                            .flex()
                                                            .items_center()
                                                            .gap(px(6.0))
                                                            .child(
                                                                div()
                                                                    .text_size(px(12.0))
                                                                    .font_weight(FontWeight::MEDIUM)
                                                                    .text_color(rgb(t.text))
                                                                    .truncate()
                                                                    .child(rem.label.clone()),
                                                            )
                                                            .when_some(rem.jump_host.clone(), |e, j| {
                                                                e.child(
                                                                    div()
                                                                        .flex_shrink_0()
                                                                        .max_w(px(110.0))
                                                                        .px(px(5.0))
                                                                        .py(px(0.5))
                                                                        .rounded(px(4.0))
                                                                        .bg(rgba(t.accent_soft))
                                                                        .text_size(px(9.5))
                                                                        .text_color(rgb(t.accent))
                                                                        .truncate()
                                                                        .child(format!("via {j}")),
                                                                )
                                                            }),
                                                    )
                                                    .child(
                                                        div()
                                                            .w_full()
                                                            .text_size(px(10.5))
                                                            .text_color(rgb(t.text_dim))
                                                            .truncate()
                                                            .child(format!("{} · {}", rem.url, rem.source_label)),
                                                    ),
                                            )
                                            .child(if rem.supports_both_backends {
                                                div()
                                                    .flex_shrink_0()
                                                    .flex()
                                                    .items_center()
                                                    .gap(px(4.0))
                                                    .child(
                                                        div()
                                                            .id(SharedString::from(format!("disc-rex-{id_base}")))
                                                            .px(px(7.0))
                                                            .py(px(3.0))
                                                            .rounded(px(6.0))
                                                            .bg(rgb(t.sidebar_hover))
                                                            .text_size(px(10.5))
                                                            .text_color(rgb(if already_rex { t.text_faint } else { t.text }))
                                                            .when(!already_rex, |e| {
                                                                e.cursor_pointer()
                                                                    .hover(move |s| s.bg(rgb(t.accent)).text_color(rgb(0xFFFFFF)))
                                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                                        this.add_discovered_remote(&rem_rex, Some(HostBackend::Rex), cx);
                                                                    }))
                                                            })
                                                            .child(if already_rex { "Rex ✓" } else { "+ Rex" }),
                                                    )
                                                    .child(
                                                        div()
                                                            .id(SharedString::from(format!("disc-hc-{id_base}")))
                                                            .px(px(7.0))
                                                            .py(px(3.0))
                                                            .rounded(px(6.0))
                                                            .bg(rgb(t.sidebar_hover))
                                                            .text_size(px(10.5))
                                                            .text_color(rgb(if already_hc { t.text_faint } else { t.accent }))
                                                            .when(!already_hc, |e| {
                                                                e.cursor_pointer()
                                                                    .hover(move |s| s.bg(rgb(t.accent)).text_color(rgb(0xFFFFFF)))
                                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                                        this.add_discovered_remote(&rem_hc, Some(HostBackend::HerdrCore), cx);
                                                                    }))
                                                            })
                                                            .child(if already_hc { "hc ✓" } else { "+ hc" }),
                                                    )
                                                    .into_any_element()
                                            } else {
                                                div()
                                                    .id(SharedString::from(format!("disc-add-{id_base}")))
                                                    .flex_shrink_0()
                                                    .px(px(9.0))
                                                    .py(px(3.0))
                                                    .rounded(px(6.0))
                                                    .bg(rgb(t.sidebar_hover))
                                                    .text_size(px(11.0))
                                                    .text_color(rgb(if already_default { t.text_faint } else { t.accent }))
                                                    .when(!already_default, |e| {
                                                        e.cursor_pointer()
                                                            .hover(move |s| s.bg(rgb(t.accent)).text_color(rgb(0xFFFFFF)))
                                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                                this.add_discovered_remote(&rem_single, None, cx);
                                                            }))
                                                    })
                                                    .child(if already_default {
                                                        lang.pick("Added ✓", "已添加 ✓")
                                                    } else {
                                                        lang.pick("+ Add", "+ 添加")
                                                    })
                                                    .into_any_element()
                                            })
                                    })),
                            )
                            .into_any_element(),
                    }),
            )
    }

    // ---- Top-Left Eye Popover: Complete Pane & Agent Activity (Status-First, Recency-Second) ----

    fn render_waiting_popover(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.theme;
        let lang = self.lang();
        let zh = lang == Lang::Zh;
        let now_ms = now_epoch_ms();

        struct ActivityItem {
            host_id: String,
            session_id: String,
            window_id: String,
            block_id: String,
            host_label: String,
            session_label: String,
            tab_label: String,
            title: String,
            detail: String,
            program: String,
            state: String,
            /// Primary status priority: 5=blocked, 4=error, 3=working, 2=done, 1=idle-agent, 0=terminal
            status_priority: u8,
            /// Secondary sort key: most recent activity timestamp (ms since epoch)
            last_activity_ms: u64,
        }

        let mut tier_waiting: Vec<ActivityItem> = Vec::new();
        let mut tier_working: Vec<ActivityItem> = Vec::new();
        let mut tier_done: Vec<ActivityItem> = Vec::new();
        let mut tier_idle: Vec<ActivityItem> = Vec::new();

        for h in &self.snapshots {
            if h.status != ConnStatus::Online {
                continue;
            }
            for s in &h.sessions {
                let s_label = if s.label.trim().is_empty() {
                    "Default".to_string()
                } else {
                    s.label.clone()
                };
                let Some(v) = h.views.get(&s.session_id) else { continue };
                for w in &v.windows {
                    let rep_meta = representative_block(w, &h.blocks).and_then(|id| h.blocks.get(&id));
                    let tab_label = window_title(w, rep_meta);
                    for b in w.terminal_blocks() {
                        let m = h.blocks.get(&b.block_id);
                        let top_st = m.and_then(|meta| meta.top_status());
                        let any_st = top_st.or_else(|| m.and_then(|meta| meta.statuses.first()));
                        let state_str = any_st
                            .map(|st| st.state.as_str())
                            .unwrap_or("terminal");

                        let (priority, reason) = match (state_str, any_st.and_then(|s| s.kind.as_deref())) {
                            ("blocked", Some("permission")) => (5u8, lang.pick("Waiting for permission", "等待授权")),
                            ("blocked", Some("question")) => (5u8, lang.pick("Waiting for answer", "等待回答")),
                            ("blocked", Some("auth")) => (5u8, lang.pick("Waiting for auth", "等待认证")),
                            ("blocked", _) => (5u8, lang.pick("Waiting for you", "等待处理")),
                            ("error", _) => (4u8, lang.pick("Failed", "失败")),
                            ("working", _) => (3u8, lang.pick("Working", "运行中")),
                            ("done", _) => (2u8, lang.pick("Done", "已完成")),
                            ("idle", _) => (1u8, lang.pick("Idle", "空闲")),
                            _ => (0u8, ""),
                        };

                        let detail = match any_st
                            .and_then(|st| st.msg.as_deref())
                            .filter(|msg| !msg.trim().is_empty())
                        {
                            Some(msg) if !reason.is_empty() => format!("{reason} · {msg}"),
                            Some(msg) => msg.to_string(),
                            None => reason.to_string(),
                        };

                        let last_activity_ms = m.map(|meta| meta.last_activity_ms).unwrap_or(0);
                        let item = ActivityItem {
                            host_id: h.config.id.clone(),
                            session_id: s.session_id.clone(),
                            window_id: w.window_id.clone(),
                            block_id: b.block_id.clone(),
                            host_label: h.config.label.clone(),
                            session_label: s_label.clone(),
                            tab_label: tab_label.clone(),
                            title: block_title(m),
                            detail,
                            program: program_name(m),
                            state: state_str.to_string(),
                            status_priority: priority,
                            last_activity_ms,
                        };

                        match priority {
                            4..=5 => tier_waiting.push(item),
                            3 => tier_working.push(item),
                            2 => tier_done.push(item),
                            _ => tier_idle.push(item),
                        }
                    }
                }
            }
        }

        // Primary sort: status priority descending; Secondary sort: most recent activity descending!
        let sort_items = |list: &mut Vec<ActivityItem>| {
            list.sort_by(|a, b| {
                b.status_priority
                    .cmp(&a.status_priority)
                    .then_with(|| b.last_activity_ms.cmp(&a.last_activity_ms))
                    .then_with(|| a.host_label.cmp(&b.host_label))
                    .then_with(|| a.title.cmp(&b.title))
            });
        };
        sort_items(&mut tier_waiting);
        sort_items(&mut tier_working);
        sort_items(&mut tier_done);
        sort_items(&mut tier_idle);

        let waiting_count = tier_waiting.len();
        let total_count = waiting_count + tier_working.len() + tier_done.len() + tier_idle.len();

        let render_row = |item: ActivityItem, t: Theme, cx: &mut Context<Self>| {
            let hid = item.host_id;
            let sid = item.session_id;
            let wid = item.window_id;
            let bid = item.block_id;
            let dot_color = match item.state.as_str() {
                "blocked" => t.blocked,
                "error" => t.error,
                "working" => t.working,
                "done" => t.online,
                "idle" => t.text_dim,
                _ => t.text_faint,
            };
            let rel_time = format_relative_time(item.last_activity_ms, now_ms, zh);
            let breadcrumb = format!("{} · {} · {}", item.host_label, item.session_label, item.tab_label);
            div()
                .id(SharedString::from(format!("wait-item-{hid}-{bid}")))
                .w_full()
                .min_w(px(0.0))
                .px(px(10.0))
                .py(px(7.5))
                .rounded(px(9.0))
                .cursor_pointer()
                .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                .flex()
                .items_center()
                .gap(px(9.0))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.waiting_open = false;
                    this.focus_pane(hid.clone(), sid.clone(), wid.clone(), bid.clone(), cx);
                }))
                .child(program_badge(&item.program, &t))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .overflow_hidden()
                        .flex()
                        .flex_col()
                        .gap(px(1.5))
                        .child(
                            div()
                                .text_size(px(12.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(t.text))
                                .truncate()
                                .child(item.title),
                        )
                        .when(!item.detail.is_empty(), |el| {
                            el.child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(rgb(dot_color))
                                    .truncate()
                                    .child(item.detail),
                            )
                        })
                        .child(
                            div()
                                .text_size(px(10.5))
                                .text_color(rgb(t.text_faint))
                                .truncate()
                                .child(breadcrumb),
                        ),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .when(!rel_time.is_empty(), |el| {
                            el.child(
                                div()
                                    .text_size(px(10.0))
                                    .text_color(rgb(t.text_faint))
                                    .child(rel_time),
                            )
                        })
                        .child(div().w(px(7.0)).h(px(7.0)).rounded(px(99.0)).bg(rgb(dot_color))),
                )
        };

        // Non-empty status sections separated by crisp 1px horizontal dividers
        let sections: Vec<(&'static str, u32, Vec<ActivityItem>)> = [
            (lang.pick("WAITING FOR YOU", "等待处理"), t.blocked, tier_waiting),
            (lang.pick("WORKING", "运行中"), t.working, tier_working),
            (lang.pick("DONE", "已完成"), t.online, tier_done),
            (lang.pick("IDLE & TERMINALS", "空闲与终端"), t.text_faint, tier_idle),
        ]
        .into_iter()
        .filter(|(_, _, items)| !items.is_empty())
        .collect();

        div()
            .id("waiting-backdrop")
            .absolute()
            .inset_0()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.waiting_open = false;
                    cx.notify();
                }),
            )
            .child(
                div()
                    .absolute()
                    .top(px(44.0))
                    .left(px(14.0))
                    .w(px(390.0))
                    .max_h(px(520.0))
                    .rounded(px(12.0))
                    .bg(rgb(t.sidebar_bg))
                    .border_1()
                    .border_color(rgb(t.border))
                    .shadow_lg()
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        div()
                            .px(px(14.0))
                            .py(px(10.0))
                            .border_b_1()
                            .border_color(rgb(t.border_subtle))
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_size(px(13.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(t.text))
                                    .child(lang.pick("Activity Overview", "全部状态与活动")),
                            )
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(rgb(if waiting_count > 0 { t.blocked } else { t.text_faint }))
                                    .child(if waiting_count > 0 {
                                        if zh {
                                            format!("{waiting_count} 项等待 · 共 {total_count} 窗格")
                                        } else {
                                            format!("{waiting_count} waiting · {total_count} total")
                                        }
                                    } else if total_count > 0 {
                                        if zh {
                                            format!("共 {total_count} 个活跃窗格")
                                        } else {
                                            format!("{total_count} active panes")
                                        }
                                    } else {
                                        lang.pick("No active panes", "暂无活跃窗格").to_string()
                                    }),
                            ),
                    )
                    .child(
                        div()
                            .id("waiting-scroll")
                            .flex_1()
                            .min_w(px(0.0))
                            .overflow_y_scroll()
                            .overflow_x_hidden()
                            .p(px(8.0))
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .when(sections.is_empty(), |el| {
                                el.child(
                                    div()
                                        .py(px(28.0))
                                        .flex()
                                        .flex_col()
                                        .items_center()
                                        .gap(px(4.0))
                                        .child(
                                            div()
                                                .text_size(px(13.0))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(rgb(t.text_dim))
                                                .child(lang.pick("No active panes", "当前没有活跃窗格")),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(11.5))
                                                .text_color(rgb(t.text_faint))
                                                .child(lang.pick("All agents and terminals across online hosts appear here.", "所有在线主机的 Agent 与终端窗格都会按状态与最近时间显示在此处")),
                                        ),
                                )
                            })
                            .children(sections.into_iter().enumerate().map(|(sec_idx, (title, color, items))| {
                                let count = items.len();
                                div()
                                    .w_full()
                                    .min_w(px(0.0))
                                    .flex()
                                    .flex_col()
                                    .gap(px(2.0))
                                    // Crisp horizontal divider between status tiers
                                    .when(sec_idx > 0, |el| {
                                        el.mt(px(6.0))
                                            .pt(px(8.0))
                                            .border_t_1()
                                            .border_color(rgb(t.border_subtle))
                                    })
                                    .child(
                                        div()
                                            .px(px(8.0))
                                            .py(px(3.0))
                                            .text_size(px(10.0))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(color))
                                            .child(format!("{title} ({count})")),
                                    )
                                    .children(items.into_iter().map(|it| render_row(it, t, cx)))
                            })),
                    )
                    .with_animation(
                        "waiting-pop-in",
                        Animation::new(Duration::from_millis(150)).with_easing(ease_out_quint()),
                        |el, d| el.mt(px(-6.0 * (1.0 - d))).opacity(d),
                    ),
            )
    }

    // ---- Top-Left ⌘ Action Menu (Multi-Shortcut Editing + Conflict Confirmation) ----

    fn render_action_menu(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.theme;
        let lang = self.lang();
        let items = self.filtered_actions();
        let selected_idx = self.action_selected_idx.min(items.len().saturating_sub(1));
        let recording = self.recording_shortcut;
        let conflict = self.shortcut_conflict.clone();

        div()
            .id("action-menu-backdrop")
            .absolute()
            .inset_0()
            .bg(rgba(0x00000055))
            .flex()
            .items_start()
            .justify_center()
            .pt(px(64.0))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.action_menu_open = false;
                    this.recording_shortcut = None;
                    this.shortcut_conflict = None;
                    cx.notify();
                }),
            )
            .child(
                div()
                    .w(px(580.0))
                    .max_h(px(520.0))
                    .rounded(px(14.0))
                    .bg(rgb(t.sidebar_bg))
                    .border_1()
                    .border_color(rgb(t.border))
                    .shadow_lg()
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    // Search header
                    .child(
                        div()
                            .h(px(44.0))
                            .px(px(14.0))
                            .border_b_1()
                            .border_color(rgb(t.border_subtle))
                            .flex()
                            .items_center()
                            .gap(px(10.0))
                            .child(icon_command(t.text_dim))
                            .child(
                                div()
                                    .flex_1()
                                    .text_size(px(13.5))
                                    .text_color(rgb(if self.action_query.is_empty() { t.text_faint } else { t.text }))
                                    .child(if self.action_query.is_empty() {
                                        lang.pick("Type an action, click a shortcut to edit, or + to add…", "输入操作名称，点击快捷键修改，或点击 + 添加多个快捷键…").to_string()
                                    } else {
                                        format!("{}▎", self.action_query)
                                    }),
                            ),
                    )
                    // Inline Conflict Confirmation Banner when a newly recorded shortcut collides with another action!
                    .when_some(conflict, |el, pending| {
                        let sc_str = pending.shortcut.display_caps().join("");
                        let conflict_names: Vec<&str> = pending
                            .conflicts
                            .iter()
                            .map(|&a| lang.action_title(a))
                            .collect();
                        let conflict_list = conflict_names.join(", ");
                        let target_name = lang.action_title(pending.target_action);
                        let msg = if lang == Lang::Zh {
                            format!("快捷键 {sc_str} 已被「{conflict_list}」占用，是否删除冲突快捷键并绑定到「{target_name}」？")
                        } else {
                            format!("{sc_str} is already bound to {conflict_list}. Remove the conflicting shortcut and bind to {target_name}?")
                        };
                        let pending_confirm = pending.clone();
                        el.child(
                            div()
                                .w_full()
                                .px(px(14.0))
                                .py(px(10.0))
                                .bg(rgba((t.blocked << 8) | 0x22))
                                .border_b_1()
                                .border_color(rgba((t.blocked << 8) | 0x66))
                                .flex()
                                .flex_col()
                                .gap(px(8.0))
                                .child(
                                    div()
                                        .w_full()
                                        .text_size(px(12.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(rgb(t.text))
                                        .child(msg),
                                )
                                .child(
                                    div()
                                        .w_full()
                                        .flex()
                                        .items_center()
                                        .justify_end()
                                        .gap(px(8.0))
                                        .child(
                                            div()
                                                .id("conflict-cancel")
                                                .h(px(26.0))
                                                .px(px(10.0))
                                                .rounded(px(6.0))
                                                .bg(rgb(t.sidebar_hover))
                                                .flex()
                                                .items_center()
                                                .text_size(px(11.5))
                                                .text_color(rgb(t.text_dim))
                                                .cursor_pointer()
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.shortcut_conflict = None;
                                                    cx.notify();
                                                }))
                                                .child(lang.pick("Cancel (Esc)", "取消 (Esc)")),
                                        )
                                        .child(
                                            div()
                                                .id("conflict-confirm")
                                                .h(px(26.0))
                                                .px(px(12.0))
                                                .rounded(px(6.0))
                                                .bg(rgb(t.accent))
                                                .flex()
                                                .items_center()
                                                .text_size(px(11.5))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(rgb(0xFFFFFF))
                                                .cursor_pointer()
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    this.config.assign_shortcut(
                                                        pending_confirm.target_action,
                                                        pending_confirm.replace_idx,
                                                        pending_confirm.shortcut.clone(),
                                                        true,
                                                    );
                                                    let _ = this.config.save();
                                                    this.shortcut_conflict = None;
                                                    cx.notify();
                                                }))
                                                .child(lang.pick("Remove Conflict & Bind (↵)", "删除冲突并绑定 (↵)")),
                                        ),
                                ),
                        )
                    })
                    // Scrollable action rows supporting multiple shortcuts per action + individual unbind + add
                    .child(
                        div()
                            .id("action-menu-scroll")
                            .flex_1()
                            .min_w(px(0.0))
                            .overflow_y_scroll()
                            .overflow_x_hidden()
                            .p(px(8.0))
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .when(items.is_empty(), |el| {
                                el.child(
                                    div()
                                        .py(px(24.0))
                                        .flex()
                                        .justify_center()
                                        .text_size(px(12.5))
                                        .text_color(rgb(t.text_faint))
                                        .child(lang.pick("No matching actions", "没有匹配的操作")),
                                )
                            })
                            .children(items.into_iter().enumerate().map(|(idx, action)| {
                                let is_sel = idx == selected_idx;
                                let rec_this = recording.and_then(|(a, slot)| (a == action).then_some(slot));
                                let shortcuts = self.config.shortcuts_for(action);
                                let row_group = SharedString::from(format!("act-row-{}", action.id()));

                                div()
                                    .id(SharedString::from(format!("act-{}", action.id())))
                                    .group(row_group.clone())
                                    .px(px(10.0))
                                    .py(px(7.0))
                                    .rounded(px(9.0))
                                    .when(rec_this.is_some(), |el| {
                                        el.bg(rgba(t.accent_soft))
                                            .border_1()
                                            .border_color(rgb(t.accent))
                                    })
                                    .when(rec_this.is_none() && is_sel, |el| el.bg(rgb(t.sidebar_active)))
                                    .when(rec_this.is_none() && !is_sel, |el| el.hover(move |s| s.bg(rgb(t.sidebar_hover))))
                                    .cursor_pointer()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(8.0))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        if this.recording_shortcut.is_some() || this.shortcut_conflict.is_some() {
                                            this.recording_shortcut = None;
                                            this.shortcut_conflict = None;
                                            cx.notify();
                                            return;
                                        }
                                        this.action_menu_open = false;
                                        this.run_action(action, window, cx);
                                        cx.notify();
                                    }))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w(px(0.0))
                                            .flex()
                                            .items_center()
                                            .gap(px(8.0))
                                            .overflow_hidden()
                                            .child(
                                                div()
                                                    .text_size(px(12.5))
                                                    .font_weight(if is_sel || rec_this.is_some() { FontWeight::MEDIUM } else { FontWeight::NORMAL })
                                                    .text_color(rgb(t.text))
                                                    .truncate()
                                                    .child(lang.action_title(action)),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(10.5))
                                                    .text_color(rgb(t.text_faint))
                                                    .child(lang.action_category(action)),
                                            ),
                                    )
                                    // Multi-shortcut keycap pills + individual × remove + "+" add shortcut button
                                    .child(
                                        div()
                                            .flex_shrink_0()
                                            .flex()
                                            .items_center()
                                            .gap(px(5.0))
                                            .children(shortcuts.iter().enumerate().map(|(sc_idx, sc)| {
                                                let is_rec_slot = rec_this == Some(Some(sc_idx));
                                                if is_rec_slot {
                                                    div()
                                                        .id(SharedString::from(format!("bind-{}-{sc_idx}", action.id())))
                                                        .px(px(7.0))
                                                        .py(px(3.0))
                                                        .rounded(px(6.0))
                                                        .bg(rgb(t.accent))
                                                        .text_size(px(11.0))
                                                        .font_weight(FontWeight::MEDIUM)
                                                        .text_color(rgb(0xFFFFFF))
                                                        .child(lang.pick("Press keys… (⌫ remove)", "请按快捷键… (⌫ 删除)"))
                                                        .into_any_element()
                                                } else {
                                                    div()
                                                        .id(SharedString::from(format!("bind-{}-{sc_idx}", action.id())))
                                                        .pl(px(4.0))
                                                        .pr(px(3.0))
                                                        .py(px(2.0))
                                                        .rounded(px(6.0))
                                                        .bg(rgb(t.pane_bg))
                                                        .border_1()
                                                        .border_color(rgb(t.border_subtle))
                                                        .hover(move |s| s.border_color(rgb(t.accent)))
                                                        .cursor_pointer()
                                                        .flex()
                                                        .items_center()
                                                        .gap(px(3.0))
                                                        .tooltip(hover_tooltip(
                                                            lang.pick("Click to rebind shortcut", "点击修改此快捷键"),
                                                            None,
                                                            t,
                                                        ))
                                                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                                        .on_click(cx.listener(move |this, _, _, cx| {
                                                            cx.stop_propagation();
                                                            this.shortcut_conflict = None;
                                                            this.recording_shortcut = Some((action, Some(sc_idx)));
                                                            this.action_selected_idx = idx;
                                                            cx.notify();
                                                        }))
                                                        .children(sc.display_caps().into_iter().map(|cap| {
                                                            div()
                                                                .min_w(px(16.0))
                                                                .px(px(3.0))
                                                                .flex()
                                                                .items_center()
                                                                .justify_center()
                                                                .text_size(px(10.5))
                                                                .font_weight(FontWeight::MEDIUM)
                                                                .text_color(rgb(t.text_dim))
                                                                .child(cap)
                                                        }))
                                                        // Direct × cancel/unbind button for this shortcut
                                                        .child(
                                                            div()
                                                                .id(SharedString::from(format!("unbind-{}-{sc_idx}", action.id())))
                                                                .w(px(15.0))
                                                                .h(px(15.0))
                                                                .rounded(px(4.0))
                                                                .flex()
                                                                .items_center()
                                                                .justify_center()
                                                                .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                                                .tooltip(hover_tooltip(
                                                                    lang.pick("Remove shortcut", "取消此快捷键"),
                                                                    None,
                                                                    t,
                                                                ))
                                                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                                    cx.stop_propagation();
                                                                    this.recording_shortcut = None;
                                                                    this.shortcut_conflict = None;
                                                                    this.config.remove_shortcut_at(action, sc_idx);
                                                                    let _ = this.config.save();
                                                                    cx.notify();
                                                                }))
                                                                .child(icon_close(t.text_faint, 9.5)),
                                                        )
                                                        .into_any_element()
                                                }
                                            }))
                                            // "+ Add shortcut" button (supports multiple shortcuts per action!)
                                            .child(if rec_this == Some(None) {
                                                div()
                                                    .id(SharedString::from(format!("add-bind-{}", action.id())))
                                                    .px(px(7.0))
                                                    .py(px(3.0))
                                                    .rounded(px(6.0))
                                                    .bg(rgb(t.accent))
                                                    .text_size(px(11.0))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(rgb(0xFFFFFF))
                                                    .child(lang.pick("Press new keys…", "请按新快捷键…"))
                                                    .into_any_element()
                                            } else {
                                                let has_any = !shortcuts.is_empty();
                                                div()
                                                    .id(SharedString::from(format!("add-bind-{}", action.id())))
                                                    .h(px(22.0))
                                                    .px(px(if has_any { 5.0 } else { 7.0 }))
                                                    .rounded(px(6.0))
                                                    .flex()
                                                    .items_center()
                                                    .justify_center()
                                                    .gap(px(3.0))
                                                    .cursor_pointer()
                                                    .when(has_any, |el| {
                                                        el.opacity(0.0)
                                                            .group_hover(row_group.clone(), |s| s.opacity(1.0))
                                                    })
                                                    .when(!has_any, |el| {
                                                        el.opacity(0.65)
                                                            .group_hover(row_group.clone(), |s| s.opacity(1.0))
                                                    })
                                                    .hover(move |s| s.bg(rgb(t.pane_bg)).border_1().border_color(rgb(t.accent)))
                                                    .tooltip(hover_tooltip(
                                                        lang.pick("Add shortcut", "添加快捷键"),
                                                        None,
                                                        t,
                                                    ))
                                                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        cx.stop_propagation();
                                                        this.shortcut_conflict = None;
                                                        this.recording_shortcut = Some((action, None));
                                                        this.action_selected_idx = idx;
                                                        cx.notify();
                                                    }))
                                                    .child(icon_plus(t.text_dim, 11.0))
                                                    .when(!has_any, |el| {
                                                        el.child(
                                                            div()
                                                                .text_size(px(10.5))
                                                                .text_color(rgb(t.text_faint))
                                                                .child(lang.pick("Add", "添加")),
                                                        )
                                                    })
                                                    .into_any_element()
                                            }),
                                    )
                            })),
                    )
                    // Footer with multi-shortcut editing hint + Reset defaults
                    .child(
                        div()
                            .h(px(36.0))
                            .px(px(14.0))
                            .border_t_1()
                            .border_color(rgb(t.border_subtle))
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(rgb(t.text_faint))
                                    .child(if recording.is_some() {
                                        lang.pick("Press key combo · ⌫ Remove · Esc Cancel", "按下组合键 · ⌫ 删除 · Esc 取消")
                                    } else {
                                        lang.pick("Click keycap to edit · × Remove · + Add multiple · ↵ Run", "点击修改 · × 取消 · + 添加多个快捷键 · ↵ 执行")
                                    }),
                            )
                            .child(
                                div()
                                    .id("reset-shortcuts")
                                    .px(px(8.0))
                                    .py(px(3.0))
                                    .rounded(px(6.0))
                                    .text_size(px(11.0))
                                    .text_color(rgb(t.text_dim))
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(rgb(t.sidebar_hover)).text_color(rgb(t.text)))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.config.keybindings.clear();
                                        this.recording_shortcut = None;
                                        this.shortcut_conflict = None;
                                        let _ = this.config.save();
                                        cx.notify();
                                    }))
                                    .child(lang.pick("Reset shortcuts", "恢复默认快捷键")),
                            ),
                    )
                    .with_animation(
                        "action-menu-in",
                        Animation::new(Duration::from_millis(150)).with_easing(ease_out_quint()),
                        |el, d| el.mt(px(-10.0 * (1.0 - d))).opacity(d),
                    ),
            )
    }
}

fn settings_nav_item(
    id: &'static str,
    label: &'static str,
    active: bool,
    t: Theme,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .px(px(10.0))
        .py(px(7.0))
        .rounded(px(9.0))
        .when(active, |el| el.bg(rgb(t.sidebar_active)))
        .when(!active, |el| el.hover(move |s| s.bg(rgb(t.sidebar_hover))))
        .text_size(px(12.5))
        .font_weight(if active { FontWeight::SEMIBOLD } else { FontWeight::NORMAL })
        .text_color(rgb(if active { t.text } else { t.text_dim }))
        .cursor_pointer()
        .on_click(on_click)
        .child(label)
}

fn pane_icon_btn(
    id: String,
    icon: impl IntoElement,
    tip: &'static str,
    shortcut: Option<String>,
    theme: Theme,
    enabled: bool,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> impl IntoElement {
    div()
        .id(SharedString::from(id))
        .w(px(24.0))
        .h(px(24.0))
        .rounded(px(6.0))
        .flex()
        .items_center()
        .justify_center()
        .tooltip(hover_tooltip(tip, shortcut, theme))
        .when(enabled, |el| {
            el.cursor_pointer()
                .hover(move |s| s.bg(rgb(theme.sidebar_hover)))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(move |ev, w, cx| {
                    cx.stop_propagation();
                    on_click(ev, w, cx);
                })
        })
        .when(!enabled, |el| el.opacity(0.32))
        .child(icon)
}

/// Native Windows 11 Minimize / Maximize-Restore / Close caption controls wired to `WindowControlArea`
/// (enabling Windows 11 Snap Layouts on Maximize hover and native caption hit-testing).
fn render_windows_caption_controls(is_maximized: bool, t: Theme, lang: Lang) -> impl IntoElement {
    div()
        .h_full()
        .flex_shrink_0()
        .flex()
        .items_center()
        .child(
            div()
                .id("win-ctrl-min")
                .w(px(44.0))
                .h_full()
                .flex()
                .items_center()
                .justify_center()
                .window_control_area(WindowControlArea::Min)
                .cursor_pointer()
                .hover(move |s| s.bg(rgb(t.tab_hover_bg)))
                .tooltip(hover_tooltip(lang.pick("Minimize", "最小化"), None, t))
                .on_click(|_, window, _| window.minimize_window())
                .child(icon_win_minimize(t.text_dim)),
        )
        .child(
            div()
                .id("win-ctrl-max")
                .w(px(44.0))
                .h_full()
                .flex()
                .items_center()
                .justify_center()
                .window_control_area(WindowControlArea::Max)
                .cursor_pointer()
                .hover(move |s| s.bg(rgb(t.tab_hover_bg)))
                .tooltip(hover_tooltip(
                    if is_maximized {
                        lang.pick("Restore", "还原")
                    } else {
                        lang.pick("Maximize", "最大化")
                    },
                    None,
                    t,
                ))
                .on_click(|_, window, _| window.zoom_window())
                .child(icon_win_maximize(is_maximized, t.text_dim)),
        )
        .child(
            div()
                .id("win-ctrl-close")
                .group("win-close")
                .w(px(46.0))
                .h_full()
                .flex()
                .items_center()
                .justify_center()
                .window_control_area(WindowControlArea::Close)
                .cursor_pointer()
                .hover(|s| s.bg(rgb(0xE81123)))
                .tooltip(hover_tooltip(lang.pick("Close", "关闭"), None, t))
                .on_click(|_, window, _| window.remove_window())
                .child(icon_win_close(t.text_dim, "win-close")),
        )
}

impl Focusable for WorkspaceView {
    fn focus_handle(&self, _cx: &gpui::App) -> FocusHandle {
        self.root_focus.clone()
    }
}

impl Render for WorkspaceView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.theme;
        let lang = self.lang();
        let is_windows = cfg!(target_os = "windows");
        let is_maximized = window.is_maximized();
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

        let right_pane: AnyElement = if let (Some(host), Some(session)) = (active_host, active_session) {
            let view = host.views.get(&session.session_id).cloned();
            let windows = view.as_ref().map(|v| v.windows.clone()).unwrap_or_default();
            let active_win = self
                .selected_window_id
                .as_deref()
                .and_then(|wid| windows.iter().find(|w| w.window_id == wid))
                .or_else(|| windows.first())
                .cloned();

            let tab_bar = self.render_tab_bar(&host, &session, &windows, window, cx);
            let body: AnyElement = if let Some(win) = active_win {
                let pane_count = win.terminal_blocks().len();
                if let Some(zoomed) = win.zoomed_block_id.as_deref() {
                    self.render_single_pane(&host, &session.session_id, &win, zoomed, pane_count, cx)
                        .into_any_element()
                } else if let Some(layout) = win.tiled_layout() {
                    self.render_pane_tree(&host, &session.session_id, &win, layout, pane_count, cx)
                } else if let Some(bid) = representative_block(&win, &host.blocks) {
                    self.render_single_pane(&host, &session.session_id, &win, &bid, pane_count, cx)
                        .into_any_element()
                } else {
                    div()
                        .size_full()
                        .rounded(px(12.0))
                        .bg(rgb(t.pane_bg))
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(13.0))
                        .text_color(rgb(t.text_dim))
                        .child("Empty tab")
                        .into_any_element()
                }
            } else {
                div()
                    .size_full()
                    .rounded(px(12.0))
                    .bg(rgb(t.pane_bg))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(13.0))
                    .text_color(rgb(t.text_dim))
                    .child("No tabs in this session — press + or ⌘T")
                    .into_any_element()
            };

            let zoom_gen = self.zoom_anim_gen;
            let animated_body: AnyElement = if zoom_gen > 0 {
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

            div()
                .flex_1()
                .h_full()
                .bg(rgb(t.workspace_bg))
                .flex()
                .flex_col()
                .overflow_hidden()
                .child(tab_bar)
                .child(
                    div()
                        .flex_1()
                        .w_full()
                        .pl(px(4.0))
                        .pr(px(10.0))
                        .pb(px(10.0))
                        .pt(px(2.0))
                        .overflow_hidden()
                        .child(animated_body),
                )
                .into_any_element()
        } else {
            div()
                .flex_1()
                .h_full()
                .bg(rgb(t.workspace_bg))
                .flex()
                .flex_col()
                .when(is_windows, |el| {
                    el.child(
                        div()
                            .h(px(42.0))
                            .w_full()
                            .window_control_area(WindowControlArea::Drag)
                            .flex()
                            .items_center()
                            .justify_end()
                            .child(render_windows_caption_controls(is_maximized, t, lang)),
                    )
                })
                .child(
                    div()
                        .flex_1()
                        .w_full()
                        .p(px(10.0))
                        .when(is_windows, |el| el.pt(px(2.0)))
                        .child(
                            div()
                                .size_full()
                                .rounded(px(12.0))
                                .bg(rgb(t.pane_bg))
                                .border_1()
                                .border_color(rgb(t.border_subtle))
                                .flex()
                                .flex_col()
                                .items_center()
                                .justify_center()
                                .gap(px(10.0))
                                .child(
                                    div()
                                        .text_size(px(16.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(t.text))
                                        .child("Retty"),
                                )
                                .child(
                                    div()
                                        .text_size(px(13.0))
                                        .text_color(rgb(t.text_dim))
                                        .child(lang.pick(
                                            "Connecting… or open Settings (⌘,) to add Rex or herdr-core hosts.",
                                            "正在连接… 或打开设置添加 Rex / herdr-core 主机。",
                                        )),
                                ),
                        ),
                )
                .into_any_element()
        };

        div()
            .id("retty-root")
            .relative()
            .size_full()
            .bg(rgb(t.workspace_bg))
            .track_focus(&self.root_focus)
            .capture_key_down(cx.listener(Self::handle_global_key))
            // Standard macOS / desktop menu bar action handlers
            .on_action(cx.listener(|this, _: &menu::OpenSettings, w, cx| this.run_action(AppAction::OpenSettings, w, cx)))
            .on_action(cx.listener(|this, _: &menu::OpenActionMenu, w, cx| this.run_action(AppAction::ActionMenu, w, cx)))
            .on_action(cx.listener(|this, _: &menu::ShowWaiting, w, cx| this.run_action(AppAction::ShowWaiting, w, cx)))
            .on_action(cx.listener(|this, _: &menu::ToggleSidebar, w, cx| this.run_action(AppAction::ToggleSidebar, w, cx)))
            .on_action(cx.listener(|this, _: &menu::NewSession, w, cx| this.run_action(AppAction::NewSession, w, cx)))
            .on_action(cx.listener(|this, _: &menu::NewTab, w, cx| this.run_action(AppAction::NewTab, w, cx)))
            .on_action(cx.listener(|this, _: &menu::SplitRight, w, cx| this.run_action(AppAction::SplitRight, w, cx)))
            .on_action(cx.listener(|this, _: &menu::SplitDown, w, cx| this.run_action(AppAction::SplitDown, w, cx)))
            .on_action(cx.listener(|this, _: &menu::ZoomPane, w, cx| this.run_action(AppAction::ZoomPane, w, cx)))
            .on_action(cx.listener(|this, _: &menu::ClosePane, w, cx| this.run_action(AppAction::ClosePane, w, cx)))
            .on_action(cx.listener(|this, _: &menu::CloseTab, w, cx| this.run_action(AppAction::CloseTab, w, cx)))
            .on_action(cx.listener(|this, _: &menu::NextTab, w, cx| this.run_action(AppAction::NextTab, w, cx)))
            .on_action(cx.listener(|this, _: &menu::PrevTab, w, cx| this.run_action(AppAction::PrevTab, w, cx)))
            .on_action(cx.listener(|this, _: &menu::FontIncrease, w, cx| this.run_action(AppAction::FontIncrease, w, cx)))
            .on_action(cx.listener(|this, _: &menu::FontDecrease, w, cx| this.run_action(AppAction::FontDecrease, w, cx)))
            .on_action(cx.listener(|this, _: &menu::FontReset, w, cx| this.run_action(AppAction::FontReset, w, cx)))
            .on_action(cx.listener(|_, _: &menu::Minimize, w, _| w.minimize_window()))
            .on_action(cx.listener(|_, _: &menu::ZoomWindow, w, _| w.zoom_window()))
            .on_action(cx.listener(|this, _: &menu::CopyText, _, cx| {
                if let (Some(hid), Some(bid)) = (this.selected_host_id.clone(), this.focused_block_id.clone()) {
                    if let Some(term) = this.terminals.get(&(hid, bid)).cloned() {
                        term.update(cx, |tv, cx| tv.copy_to_clipboard(cx));
                    }
                }
            }))
            .on_action(cx.listener(|this, _: &menu::PasteText, _, cx| {
                if let (Some(hid), Some(bid)) = (this.selected_host_id.clone(), this.focused_block_id.clone()) {
                    if let Some(term) = this.terminals.get(&(hid, bid)).cloned() {
                        term.update(cx, |tv, cx| tv.paste_from_clipboard(cx));
                    }
                }
            }))
            .flex()
            .flex_row()
            .overflow_hidden()
            .child(self.render_sidebar(cx))
            .child(right_pane)
            .when(self.waiting_open, |el| el.child(self.render_waiting_popover(cx)))
            .when(self.action_menu_open, |el| el.child(self.render_action_menu(cx)))
            .when_some(self.settings_open, |el, tab| el.child(self.render_settings_modal(tab, cx)))
    }
}
