use crate::config::{normalize_host_url, AppConfig, HostConfig};
use crate::rex::protocol::{status_rank, LayoutNode, SessionSummary, WindowView};
use crate::state::host::{
    block_title, display_program, pretty_path, program_name, representative_block, window_title,
    Backend, BlockMeta, ConnStatus, HostCommand, HostSnapshot,
};
use crate::ui::drag::{compute_reorder_before, DragGhostView, DragPane, DragSession, DragTab};
use crate::ui::icons::{icon_sidebar, icon_split_down, icon_split_right, icon_zoom};
use crate::ui::terminal_view::TerminalView;
use crate::ui::theme::{program_badge, Theme};
use gpui::{
    div, ease_out_quint, prelude::*, px, rgb, rgba, Animation, AnimationExt, AnyElement, Context,
    Entity, FocusHandle, Focusable, FontWeight, IntoElement, KeyDownEvent, MouseButton, Render,
    SharedString, Window,
};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

const SIDEBAR_WIDTH: f32 = 244.0;
const FONT_CHOICES: &[&str] = &["Menlo", "SF Mono", "JetBrains Mono", "Cascadia Mono", "Consolas"];

#[derive(Clone, Copy, PartialEq, Eq)]
enum SettingsTab {
    Appearance,
    Hosts,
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
    agents_only: bool,

    // Cached TerminalView entities per (host_id, block_id)
    terminals: HashMap<(String, String), Entity<TerminalView>>,

    // Settings modal state (Appearance & Themes + Hosts manager)
    settings_open: Option<SettingsTab>,
    add_host_address: String,
    add_host_label: String,
    add_host_focus_field: usize, // 0 = address, 1 = label
    add_host_error: Option<String>,
    modal_focus: FocusHandle,

    root_focus: FocusHandle,
}

impl WorkspaceView {
    pub fn new(backend: Arc<Backend>, config: AppConfig, cx: &mut Context<Self>) -> Self {
        let theme = Theme::by_name(&config.theme);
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
            agents_only: false,
            terminals: HashMap::new(),
            settings_open: None,
            add_host_address: String::new(),
            add_host_label: String::new(),
            add_host_focus_field: 0,
            add_host_error: None,
            modal_focus,
            root_focus,
        };
        view.ensure_valid_selection();
        view
    }

    fn refresh_from_backend(&mut self, cx: &mut Context<Self>) {
        self.snapshots = self.backend.snapshots();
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

    fn select_theme(&mut self, theme: Theme, cx: &mut Context<Self>) {
        self.theme = theme;
        self.config.theme = theme.id.to_string();
        self.backend
            .set_default_colors(theme.term_fg, theme.term_bg, theme.term_cursor);
        let _ = self.config.save();
        self.refresh_from_backend(cx);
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
        self.settings_open = Some(tab);
        self.add_host_error = None;
        if tab == SettingsTab::Hosts {
            self.add_host_focus_field = 0;
        }
        window.focus(&self.modal_focus, cx);
        cx.notify();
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
        if self.settings_open.is_some() {
            self.handle_settings_key(ev, cx);
            return;
        }
        let cmd = if cfg!(target_os = "macos") {
            ks.modifiers.platform
        } else {
            ks.modifiers.control && ks.modifiers.shift
        };
        if !cmd {
            return;
        }
        match ks.key.to_ascii_lowercase().as_str() {
            "," => {
                self.open_settings(SettingsTab::Appearance, window, cx);
                cx.stop_propagation();
            }
            "b" => {
                self.toggle_sidebar(cx);
                cx.stop_propagation();
            }
            "t" => {
                if let (Some(hid), Some(sid)) = (self.selected_host_id.clone(), self.selected_session_id.clone()) {
                    self.backend.send(HostCommand::NewWindow { host_id: hid, session_id: sid });
                    cx.stop_propagation();
                }
            }
            "d" => {
                if let (Some(hid), Some(sid), Some(bid)) = (
                    self.selected_host_id.clone(),
                    self.selected_session_id.clone(),
                    self.focused_block_id.clone(),
                ) {
                    let dir = if ks.modifiers.shift { "vertical" } else { "horizontal" };
                    self.backend.send(HostCommand::SplitBlock {
                        host_id: hid,
                        session_id: sid,
                        anchor_block_id: bid,
                        direction: dir.into(),
                    });
                    cx.stop_propagation();
                }
            }
            "w" => {
                if let (Some(hid), Some(sid), Some(bid)) = (
                    self.selected_host_id.clone(),
                    self.selected_session_id.clone(),
                    self.focused_block_id.clone(),
                ) {
                    self.backend.send(HostCommand::CloseBlock {
                        host_id: hid,
                        session_id: sid,
                        block_id: bid,
                    });
                    cx.stop_propagation();
                }
            }
            "=" | "+" => {
                self.step_font_size(1.0, cx);
                cx.stop_propagation();
            }
            "-" => {
                self.step_font_size(-1.0, cx);
                cx.stop_propagation();
            }
            _ => {}
        }
    }

    fn handle_settings_key(&mut self, ev: &KeyDownEvent, cx: &mut Context<Self>) {
        let ks = &ev.keystroke;
        if ks.key.eq_ignore_ascii_case("escape") {
            self.settings_open = None;
            self.add_host_error = None;
            cx.notify();
            cx.stop_propagation();
            return;
        }
        if self.settings_open != Some(SettingsTab::Hosts) {
            return;
        }
        match ks.key.to_ascii_lowercase().as_str() {
            "tab" => {
                self.add_host_focus_field = (self.add_host_focus_field + 1) % 2;
                cx.notify();
                cx.stop_propagation();
            }
            "enter" | "return" => {
                self.submit_add_host(cx);
                cx.stop_propagation();
            }
            "backspace" => {
                let target = if self.add_host_focus_field == 0 {
                    &mut self.add_host_address
                } else {
                    &mut self.add_host_label
                };
                target.pop();
                self.add_host_error = None;
                cx.notify();
                cx.stop_propagation();
            }
            "v" if ks.modifiers.platform || ks.modifiers.control => {
                if let Some(item) = cx.read_from_clipboard() {
                    if let Some(text) = item.text() {
                        let target = if self.add_host_focus_field == 0 {
                            &mut self.add_host_address
                        } else {
                            &mut self.add_host_label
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
                        let target = if self.add_host_focus_field == 0 {
                            &mut self.add_host_address
                        } else {
                            &mut self.add_host_label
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
        match normalize_host_url(&self.add_host_address) {
            Ok(url) => {
                let cfg = HostConfig::new(self.add_host_label.clone(), url);
                self.backend.send(HostCommand::AddHost { config: cfg });
                self.add_host_address.clear();
                self.add_host_label.clear();
                self.add_host_error = None;
                cx.notify();
            }
            Err(err) => {
                self.add_host_error = Some(err);
                cx.notify();
            }
        }
    }

    // ---- Level 1: Rex macOS-style Left Sidebar (Hosts & Sessions) ----

    fn render_sidebar(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.theme;
        let selected_hid = self.selected_host_id.clone();
        let selected_sid = self.selected_session_id.clone();
        let agents_only = self.agents_only;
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

        let first_online_host = snapshots
            .iter()
            .find(|h| h.status == ConnStatus::Online)
            .map(|h| h.config.id.clone());
        let new_session_host = selected_hid.clone().or_else(|| first_online_host.clone());

        let inner = div()
            .w(px(SIDEBAR_WIDTH))
            .h_full()
            .flex_shrink_0()
            .bg(rgb(t.sidebar_bg))
            .flex()
            .flex_col()
            // Top bar matching Rex.app button placement:
            // [traffic lights] [◧ sidebar]        [◉ filter] [⌘/⚙] [+ new session]
            .child(
                div()
                    .h(px(42.0))
                    .pl(px(if cfg!(target_os = "macos") { 78.0 } else { 12.0 }))
                    .pr(px(10.0))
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
                            .text_size(px(13.0))
                            .text_color(rgb(t.text_dim))
                            .cursor_pointer()
                            .hover(move |s| s.bg(rgb(t.sidebar_hover)).text_color(rgb(t.text)))
                            .on_click(cx.listener(|this, _, _, cx| this.toggle_sidebar(cx)))
                            .child(icon_sidebar(t.text_dim)),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(2.0))
                            .child(
                                // Active-agents filter eye icon with subtle blue dot badge (like Rex.app!)
                                div()
                                    .id("filter-agents")
                                    .relative()
                                    .w(px(26.0))
                                    .h(px(26.0))
                                    .rounded(px(7.0))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_size(px(13.0))
                                    .when(agents_only, |el| el.bg(rgb(t.sidebar_active)).text_color(rgb(t.accent)))
                                    .when(!agents_only, |el| el.text_color(rgb(t.text_dim)))
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(rgb(t.sidebar_hover)).text_color(rgb(t.text)))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.agents_only = !this.agents_only;
                                        cx.notify();
                                    }))
                                    .child("◉")
                                    .when(any_active_agent, |el| {
                                        el.child(
                                            div()
                                                .absolute()
                                                .top(px(4.0))
                                                .right(px(4.0))
                                                .w(px(5.0))
                                                .h(px(5.0))
                                                .rounded(px(99.0))
                                                .bg(rgb(t.accent)),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .id("top-settings")
                                    .w(px(26.0))
                                    .h(px(26.0))
                                    .rounded(px(7.0))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_size(px(13.0))
                                    .text_color(rgb(t.text_dim))
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(rgb(t.sidebar_hover)).text_color(rgb(t.text)))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.open_settings(SettingsTab::Appearance, window, cx);
                                    }))
                                    .child("⌘"),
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
                                    .text_size(px(15.0))
                                    .text_color(rgb(t.text_dim))
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(rgb(t.sidebar_hover)).text_color(rgb(t.text)))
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
                                    .child("+"),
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
                        let host_icon = match host.status {
                            ConnStatus::Offline => "!",
                            _ if is_local => "⌂",
                            _ => "◎",
                        };
                        let icon_color = match host.status {
                            ConnStatus::Offline => t.blocked,
                            ConnStatus::Connecting => t.text_faint,
                            ConnStatus::Online => t.text_dim,
                        };
                        let session_ids: Vec<String> = host.sessions.iter().map(|s| s.session_id.clone()).collect();
                        let sessions_to_show: Vec<SessionSummary> = host
                            .sessions
                            .iter()
                            .filter(|s| {
                                if !agents_only {
                                    return true;
                                }
                                host.views
                                    .get(&s.session_id)
                                    .map(|v| {
                                        v.windows.iter().any(|w| {
                                            w.terminal_blocks().iter().any(|b| {
                                                host.blocks
                                                    .get(&b.block_id)
                                                    .and_then(|m| m.top_status())
                                                    .is_some()
                                            })
                                        })
                                    })
                                    .unwrap_or(false)
                            })
                            .cloned()
                            .collect();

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
                                            .child(div().text_size(px(11.5)).text_color(rgb(icon_color)).child(host_icon))
                                            .child(
                                                div()
                                                    .text_size(px(12.0))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(rgb(t.text_dim))
                                                    .truncate()
                                                    .child(host.config.label.clone()),
                                            ),
                                    )
                                    .child({
                                        let hid_btn = hid.clone();
                                        let is_online = host.status == ConnStatus::Online;
                                        div()
                                            .id(SharedString::from(format!("host-act-{hid}")))
                                            .w(px(20.0))
                                            .h(px(20.0))
                                            .rounded(px(6.0))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .text_size(px(13.0))
                                            .text_color(rgb(t.text_faint))
                                            .cursor_pointer()
                                            .hover(move |s| s.bg(rgb(t.sidebar_hover)).text_color(rgb(t.text)))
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
                                            .child(if is_online { "+" } else { "↻" })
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
                                let rep_prog = metas
                                    .first()
                                    .map(|m| program_name(Some(m)))
                                    .unwrap_or_default();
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

                                div()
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
                                    .child(program_badge(&rep_prog, &t))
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
                                    })
                            }))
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
                            .text_size(px(14.0))
                            .text_color(rgb(t.text_dim))
                            .cursor_pointer()
                            .hover(move |s| s.bg(rgb(t.sidebar_hover)).text_color(rgb(t.text)))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_settings(SettingsTab::Appearance, window, cx);
                            }))
                            .child("⚙"),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(4.0))
                            .when_some(first_online_host, |el, hid| {
                                el.child(
                                    div()
                                        .id("footer-sync-hosts")
                                        .w(px(26.0))
                                        .h(px(26.0))
                                        .rounded(px(7.0))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .text_size(px(13.0))
                                        .text_color(rgb(t.text_dim))
                                        .cursor_pointer()
                                        .hover(move |s| s.bg(rgb(t.sidebar_hover)).text_color(rgb(t.text)))
                                        .on_click(cx.listener(move |this, _, _, _| {
                                            this.backend.send(HostCommand::ImportHosts {
                                                from_host_id: hid.clone(),
                                            });
                                        }))
                                        .child("⇄"),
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
                                    .text_size(px(14.0))
                                    .text_color(rgb(t.text_dim))
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(rgb(t.sidebar_hover)).text_color(rgb(t.text)))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.open_settings(SettingsTab::Hosts, window, cx);
                                    }))
                                    .child("◎"),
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
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let t = self.theme;
        let hid = host.config.id.clone();
        let sid = session.session_id.clone();
        let sel_wid = self.selected_window_id.clone();
        let ordered_wids: Vec<String> = windows.iter().map(|w| w.window_id.clone()).collect();
        let need_left_traffic_pad = !self.sidebar_open && cfg!(target_os = "macos");

        div()
            .h(px(42.0))
            .w_full()
            .bg(rgb(t.tabbar_bg))
            .pl(px(if need_left_traffic_pad { 78.0 } else { 4.0 }))
            .pr(px(10.0))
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
                        .text_size(px(13.0))
                        .text_color(rgb(t.text_dim))
                        .cursor_pointer()
                        .hover(move |s| s.bg(rgb(t.tab_hover_bg)).text_color(rgb(t.text)))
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
                        let pane_count = w.terminal_blocks().len();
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

                        div()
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
                            .child(program_badge(&prog, &t))
                            .child(
                                div()
                                    .max_w(px(170.0))
                                    .text_size(px(12.0))
                                    .font_weight(if is_sel { FontWeight::MEDIUM } else { FontWeight::NORMAL })
                                    .text_color(rgb(if is_sel { t.text } else { t.text_dim }))
                                    .truncate()
                                    .child(title),
                            )
                            .when(pane_count > 1, |el| {
                                el.child(
                                    div()
                                        .px(px(5.0))
                                        .py(px(1.0))
                                        .rounded(px(99.0))
                                        .bg(rgb(t.sidebar_active))
                                        .text_size(px(9.5))
                                        .text_color(rgb(t.accent))
                                        .child(format!("{pane_count}")),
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
                                    .w(px(16.0))
                                    .h(px(16.0))
                                    .rounded(px(5.0))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_size(px(11.0))
                                    .text_color(rgb(t.text_faint))
                                    .hover(move |s| s.bg(rgb(t.sidebar_active)).text_color(rgb(t.text)))
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.backend.send(HostCommand::CloseWindow {
                                            host_id: hid_close.clone(),
                                            session_id: sid_close.clone(),
                                            window_id: wid_close.clone(),
                                        });
                                    }))
                                    .child("×"),
                            )
                    }))
                    .child({
                        let hid_new = hid.clone();
                        let sid_new = sid.clone();
                        let hid_drop = hid.clone();
                        let sid_drop = sid.clone();
                        let hid_chk = hid.clone();
                        let sid_chk = sid.clone();
                        div()
                            .id("new-tab-btn")
                            .w(px(28.0))
                            .h(px(28.0))
                            .ml(px(2.0))
                            .rounded(px(9.0))
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(15.0))
                            .text_color(rgb(t.text_dim))
                            .cursor_pointer()
                            .hover(move |s| s.bg(rgb(t.tab_hover_bg)).text_color(rgb(t.text)))
                            .drag_over::<DragPane>(move |style, drag, _, _| {
                                if drag.host_id == hid_chk && drag.session_id == sid_chk {
                                    style.bg(rgba(t.accent_soft)).border_1().border_color(rgb(t.accent)).text_color(rgb(t.accent))
                                } else {
                                    style
                                }
                            })
                            .on_drop(cx.listener(move |this, drag: &DragPane, _, _| {
                                if drag.host_id == hid_drop && drag.session_id == sid_drop {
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
                            .child("+")
                    }),
            )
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

        let pane_group = SharedString::from(format!("pane-grp-{hid}-{bid}"));
        let _ = pane_count;

        // Each split pane is its own modern floating rounded-[12px] card with unified background!
        div()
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
                if drag.source_window_id == wid_drop {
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
            // Seamless Rex macOS pane titlebar: SAME background as pane body, NO divider line!
            .child(
                div()
                    .id(SharedString::from(format!("pane-hdr-{bid}")))
                    .h(px(36.0))
                    .w_full()
                    .px(px(12.0))
                    .bg(rgb(t.pane_bg))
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
                                t,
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
                                t,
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
                                icon_zoom(is_zoomed, t.text_dim),
                                t,
                                cx.listener(move |this, _, _, _| {
                                    this.backend.send(HostCommand::ZoomBlock {
                                        host_id: hid_zoom.clone(),
                                        session_id: sid_zoom.clone(),
                                        block_id: bid_zoom.clone(),
                                    });
                                }),
                            ))
                            .child(pane_icon_btn(
                                format!("close-{bid}"),
                                div().text_size(px(14.0)).text_color(rgb(t.text_dim)).child("×"),
                                t,
                                cx.listener(move |this, _, _, _| {
                                    this.backend.send(HostCommand::CloseBlock {
                                        host_id: hid_close.clone(),
                                        session_id: sid_close.clone(),
                                        block_id: bid_close.clone(),
                                    });
                                }),
                            )),
                    ),
            )
            // Live libghostty-vt GPU terminal canvas (seamless continuation of pane_bg)
            .child(div().flex_1().w_full().pb(px(4.0)).overflow_hidden().child(terminal_entity))
    }

    // ---- Settings Modal (Appearance/Themes + Host Management) ----

    fn render_settings_modal(&self, tab: SettingsTab, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.theme;
        let first_online_host = self
            .snapshots
            .iter()
            .find(|h| h.status == ConnStatus::Online)
            .map(|h| h.config.id.clone());

        let content: AnyElement = match tab {
            SettingsTab::Appearance => {
                let current_id = self.theme.id;
                let font_size = self.config.font_size;
                let current_font = self.config.font_family.clone();

                div()
                    .id("settings-appearance-scroll")
                    .flex_1()
                    .overflow_y_scroll()
                    .p(px(20.0))
                    .flex()
                    .flex_col()
                    .gap(px(18.0))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .text_size(px(13.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(t.text))
                                    .child("Theme"),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .gap(px(10.0))
                                    .children(Theme::ALL.iter().copied().map(|th| {
                                        let active = th.id == current_id;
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
                                                this.select_theme(th, cx);
                                            }))
                                            // Mini window preview swatch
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
                                    })),
                            ),
                    )
                    // Font size stepper
                    .child(
                        div()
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
                                    .child(div().text_size(px(12.5)).font_weight(FontWeight::MEDIUM).text_color(rgb(t.text)).child("Font size"))
                                    .child(div().text_size(px(11.0)).text_color(rgb(t.text_dim)).child("Use ⌘+ / ⌘- anytime to zoom")),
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
                            .flex()
                            .flex_col()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .text_size(px(13.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(t.text))
                                    .child("Terminal Font"),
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
                let addr_active = self.add_host_focus_field == 0;
                let lbl_active = self.add_host_focus_field == 1;
                let snaps = self.snapshots.clone();

                div()
                    .id("settings-hosts-scroll")
                    .flex_1()
                    .overflow_y_scroll()
                    .p(px(20.0))
                    .flex()
                    .flex_col()
                    .gap(px(14.0))
                    // Configured hosts list
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_size(px(13.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(t.text))
                                    .child("Configured Hosts"),
                            )
                            .when_some(first_online_host, |el, hid| {
                                el.child(
                                    div()
                                        .id("settings-sync-hosts")
                                        .px(px(10.0))
                                        .py(px(4.0))
                                        .rounded(px(7.0))
                                        .bg(rgb(t.sidebar_hover))
                                        .text_size(px(11.5))
                                        .text_color(rgb(t.accent))
                                        .cursor_pointer()
                                        .on_click(cx.listener(move |this, _, _, _| {
                                            this.backend.send(HostCommand::ImportHosts {
                                                from_host_id: hid.clone(),
                                            });
                                        }))
                                        .child("Sync from rex hosts"),
                                )
                            }),
                    )
                    .child(
                        div()
                            .rounded(px(10.0))
                            .bg(rgb(t.pane_bg))
                            .border_1()
                            .border_color(rgb(t.border_subtle))
                            .flex()
                            .flex_col()
                            .children(snaps.into_iter().enumerate().map(|(i, h)| {
                                let hid_re = h.config.id.clone();
                                let hid_rm = h.config.id.clone();
                                let dot_color = match h.status {
                                    ConnStatus::Online => t.online,
                                    ConnStatus::Connecting => t.text_faint,
                                    ConnStatus::Offline => t.blocked,
                                };
                                div()
                                    .px(px(12.0))
                                    .py(px(9.0))
                                    .when(i > 0, |el| el.border_t_1().border_color(rgb(t.border_subtle)))
                                    .flex()
                                    .items_center()
                                    .gap(px(10.0))
                                    .child(div().w(px(7.0)).h(px(7.0)).rounded(px(99.0)).bg(rgb(dot_color)))
                                    .child(
                                        div()
                                            .flex_1()
                                            .overflow_hidden()
                                            .flex()
                                            .flex_col()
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
                                                            .text_size(px(10.5))
                                                            .text_color(rgb(t.error))
                                                            .truncate()
                                                            .child(err),
                                                    )
                                                },
                                            ),
                                    )
                                    .child(
                                        div()
                                            .id(SharedString::from(format!("host-recon-{hid_re}")))
                                            .w(px(24.0))
                                            .h(px(24.0))
                                            .rounded(px(6.0))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .text_size(px(12.0))
                                            .text_color(rgb(t.text_dim))
                                            .cursor_pointer()
                                            .hover(move |s| s.bg(rgb(t.sidebar_hover)).text_color(rgb(t.text)))
                                            .on_click(cx.listener(move |this, _, _, _| {
                                                this.backend.send(HostCommand::Reconnect {
                                                    host_id: hid_re.clone(),
                                                });
                                            }))
                                            .child("↻"),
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
                                            .text_size(px(13.0))
                                            .text_color(rgb(t.text_dim))
                                            .cursor_pointer()
                                            .hover(move |s| s.bg(rgb(t.sidebar_hover)).text_color(rgb(t.error)))
                                            .on_click(cx.listener(move |this, _, _, _| {
                                                this.backend.send(HostCommand::RemoveHost {
                                                    host_id: hid_rm.clone(),
                                                });
                                            }))
                                            .child("×"),
                                    )
                            })),
                    )
                    // Add host form
                    .child(
                        div()
                            .p(px(14.0))
                            .rounded(px(10.0))
                            .bg(rgb(t.pane_bg))
                            .border_1()
                            .border_color(rgb(t.border_subtle))
                            .flex()
                            .flex_col()
                            .gap(px(10.0))
                            .child(
                                div()
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(t.text))
                                    .child("Add Host"),
                            )
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(rgb(t.text_dim))
                                    .child("Supports Tailscale (mac-rex.tail1234.ts.net), SSH (ssh://user@host or ~/.ssh/config alias), HTTP, or local://."),
                            )
                            .child(
                                div()
                                    .id("field-addr")
                                    .h(px(32.0))
                                    .px(px(10.0))
                                    .rounded(px(8.0))
                                    .bg(rgb(t.sidebar_bg))
                                    .border_1()
                                    .border_color(rgb(if addr_active { t.accent } else { t.border }))
                                    .flex()
                                    .items_center()
                                    .text_size(px(12.5))
                                    .text_color(rgb(if self.add_host_address.is_empty() { t.text_faint } else { t.text }))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.add_host_focus_field = 0;
                                        cx.notify();
                                    }))
                                    .child(if self.add_host_address.is_empty() {
                                        if addr_active {
                                            "▎ssh://user@host or mac-rex.tail1234.ts.net".to_string()
                                        } else {
                                            "ssh://user@host or mac-rex.tail1234.ts.net".to_string()
                                        }
                                    } else if addr_active {
                                        format!("{}▎", self.add_host_address)
                                    } else {
                                        self.add_host_address.clone()
                                    }),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(8.0))
                                    .child(
                                        div()
                                            .id("field-label")
                                            .flex_1()
                                            .h(px(32.0))
                                            .px(px(10.0))
                                            .rounded(px(8.0))
                                            .bg(rgb(t.sidebar_bg))
                                            .border_1()
                                            .border_color(rgb(if lbl_active { t.accent } else { t.border }))
                                            .flex()
                                            .items_center()
                                            .text_size(px(12.5))
                                            .text_color(rgb(if self.add_host_label.is_empty() { t.text_faint } else { t.text }))
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.add_host_focus_field = 1;
                                                cx.notify();
                                            }))
                                            .child(if self.add_host_label.is_empty() {
                                                "Name (optional)".to_string()
                                            } else if lbl_active {
                                                format!("{}▎", self.add_host_label)
                                            } else {
                                                self.add_host_label.clone()
                                            }),
                                    )
                                    .child(
                                        div()
                                            .id("modal-connect")
                                            .h(px(32.0))
                                            .px(px(14.0))
                                            .rounded(px(8.0))
                                            .bg(rgb(t.accent))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .text_size(px(12.0))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(0xFFFFFF))
                                            .cursor_pointer()
                                            .on_click(cx.listener(|this, _, _, cx| this.submit_add_host(cx)))
                                            .child("Add"),
                                    ),
                            )
                            .when_some(self.add_host_error.clone(), |el, err| {
                                el.child(div().text_size(px(11.0)).text_color(rgb(t.error)).child(err))
                            }),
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
                    this.add_host_error = None;
                    cx.notify();
                }),
            )
            .child(
                div()
                    .w(px(660.0))
                    .h(px(500.0))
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
                            .w(px(164.0))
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
                                    .child("Settings"),
                            )
                            .child(settings_nav_item(
                                "nav-appearance",
                                "☀  Appearance",
                                tab == SettingsTab::Appearance,
                                t,
                                cx.listener(|this, _, _, cx| {
                                    this.settings_open = Some(SettingsTab::Appearance);
                                    cx.notify();
                                }),
                            ))
                            .child(settings_nav_item(
                                "nav-hosts",
                                "◎  Hosts",
                                tab == SettingsTab::Hosts,
                                t,
                                cx.listener(|this, _, _, cx| {
                                    this.settings_open = Some(SettingsTab::Hosts);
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
                                        cx.notify();
                                    }))
                                    .child("Done"),
                            ),
                    )
                    // Right settings body
                    .child(content),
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
    theme: Theme,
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
        .cursor_pointer()
        .hover(move |s| s.bg(rgb(theme.sidebar_hover)))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(move |ev, w, cx| {
            cx.stop_propagation();
            on_click(ev, w, cx);
        })
        .child(icon)
}

impl Focusable for WorkspaceView {
    fn focus_handle(&self, _cx: &gpui::App) -> FocusHandle {
        self.root_focus.clone()
    }
}

impl Render for WorkspaceView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.theme;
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

            let tab_bar = self.render_tab_bar(&host, &session, &windows, cx);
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
                        .child(body),
                )
                .into_any_element()
        } else {
            div()
                .flex_1()
                .h_full()
                .bg(rgb(t.workspace_bg))
                .p(px(10.0))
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
                                .child("Connecting to Rex… or open Settings (⚙ / ⌘,) to add Tailscale or SSH hosts."),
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
            .on_key_down(cx.listener(Self::handle_global_key))
            .flex()
            .flex_row()
            .overflow_hidden()
            .child(self.render_sidebar(cx))
            .child(right_pane)
            .when_some(self.settings_open, |el, tab| el.child(self.render_settings_modal(tab, cx)))
    }
}
