use super::*;

impl WorkspaceView {
    // ---- Collapsed-Sidebar Session Switcher Pill Button ----

    pub(super) fn render_session_switcher_button(
        &self,
        active: Option<(&HostSnapshot, &SessionSummary, Option<&WindowView>)>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let t = self.theme;
        let lang = self.lang();
        let open = self.session_switcher_open;
        let vertical_tabs = self.config.vertical_tabs;
        let pill_bg = if open {
            rgb(if t.dark { t.sidebar_active } else { t.tab_active_bg }).into()
        } else if t.dark {
            rgba((t.pane_bg << 8) | 0xA8)
        } else {
            rgba((t.sidebar_hover << 8) | 0xB8)
        };
        let pill_border = if open {
            rgb(t.accent).into()
        } else if t.dark {
            rgba(0xFFFFFF18)
        } else {
            rgba((t.border << 8) | 0x80)
        };

        let (lead_icon, session_label, active_tab_label): (AnyElement, String, Option<String>) =
            if let Some((host, session, active_win)) = active {
                let s_lbl = if session.label.trim().is_empty() {
                    "Default".to_string()
                } else {
                    session.label.clone()
                };
                let rep_meta = active_win.and_then(|w| {
                    representative_block(w, &host.blocks).and_then(|id| host.blocks.get(&id))
                });
                let icon_el: AnyElement = if let Some(meta) = rep_meta {
                    program_badge(&program_name(Some(meta)), &t).into_any_element()
                } else if host.config.url.starts_with("local://") {
                    icon_laptop(t.text_dim, 13.0).into_any_element()
                } else {
                    icon_globe(t.text_dim, 13.0).into_any_element()
                };
                let tab_lbl = if vertical_tabs {
                    active_win.map(|w| split_window_title_parts(w, rep_meta).0)
                } else {
                    None
                };
                (icon_el, s_lbl, tab_lbl)
            } else {
                (
                    icon_laptop(t.text_dim, 13.0).into_any_element(),
                    lang.pick("Sessions", "切换会话").to_string(),
                    None,
                )
            };

        let tooltip_lbl = if vertical_tabs {
            lang.pick("Switch Session & Tab", "切换会话与标签页")
        } else {
            lang.pick("Switch Session", "切换会话")
        };

        div()
            .id("session-switcher-btn")
            .h(px(28.0))
            .max_w(px(if vertical_tabs { 280.0 } else { 190.0 }))
            .px(px(9.0))
            .rounded(px(999.0))
            .bg(pill_bg)
            .border_1()
            .border_color(pill_border)
            .flex()
            .items_center()
            .gap(px(6.0))
            .cursor_pointer()
            .hover(move |s| s.bg(rgb(t.tab_hover_bg)))
            .tooltip(hover_tooltip(tooltip_lbl, None, t))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(|this, _, _, cx| {
                cx.stop_propagation();
                this.toggle_session_switcher(cx);
            }))
            .child(lead_icon)
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .overflow_hidden()
                    .flex()
                    .items_center()
                    .gap(px(4.5))
                    .child(
                        div()
                            .when(active_tab_label.is_some(), |el| el.flex_shrink_0().max_w(px(110.0)).truncate())
                            .when(active_tab_label.is_none(), |el| el.min_w(px(0.0)).truncate())
                            .text_size(px(12.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(t.text))
                            .child(session_label),
                    )
                    .when_some(active_tab_label, |el, tab_lbl| {
                        el.child(
                            div()
                                .flex_shrink_0()
                                .text_size(px(11.0))
                                .text_color(rgb(t.text_faint))
                                .child("·"),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .overflow_hidden()
                                .truncate()
                                .text_size(px(11.5))
                                .text_color(rgb(t.text_dim))
                                .child(tab_lbl),
                        )
                    }),
            )
            .child(icon_arrow_down(if open { t.text } else { t.text_dim }, 11.0))
    }

    // ---- Level 2: Modern Rounded Horizontal Tab Bar ----

    pub(super) fn render_tab_bar(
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
        let sc_new_float = self.shortcut_hint(AppAction::NewFloatingPane);
        let sc_close_tab = self.shortcut_hint(AppAction::CloseTab);
        let hid = host.config.id.clone();
        let sid = session.session_id.clone();
        let sel_wid = self.selected_window_id.clone();
        let ordered_wids: Vec<String> = windows.iter().map(|w| w.window_id.clone()).collect();
        let need_left_traffic_pad = !self.sidebar_open && cfg!(target_os = "macos") && !window.is_fullscreen();
        let is_windows = cfg!(target_os = "windows")
            || (cfg!(target_os = "linux")
                && matches!(window.window_decorations(), gpui::Decorations::Client { .. }));
        let is_maximized = window.is_maximized();
        let tab_anim_visible = self.should_animate(window);
        let tab_work_alpha = if tab_anim_visible {
            let delta = self.anim_phase(1200);
            0.35 + 0.65 * (delta * std::f32::consts::TAU).sin().abs()
        } else {
            0.65
        };
        let shell_picker_open = self.shell_picker_open;
        let phone_mode = self.config.phone_mode;
        let show_horizontal_tabs = !self.config.vertical_tabs && !phone_mode;
        let bar_h = if !show_horizontal_tabs && !phone_mode && self.sidebar_open {
            32.0
        } else {
            TOP_BAR_HEIGHT
        };
        let active_win_ref = sel_wid
            .as_deref()
            .and_then(|wid| windows.iter().find(|w| w.window_id == wid))
            .or_else(|| windows.first());
        let hov_wid = self.hovered_tab_id.clone();

        // Rex-style unified capsule tab bar colors over frosted glass backdrop:
        // Light themes: translucent frosted trough with crisp white raised active pill (#FFFFFF).
        // Dark themes: dark translucent trough with raised lighter active pill (sidebar_active).
        let track_bg_rgb = if t.dark { t.pane_bg } else { t.sidebar_hover };
        let track_bg = if t.dark {
            rgba((track_bg_rgb << 8) | 0xA8)
        } else {
            rgba((track_bg_rgb << 8) | 0xB0)
        };
        let track_border = if t.dark {
            rgba(0xFFFFFF16)
        } else {
            rgba((t.border << 8) | 0x70)
        };
        let active_pill_bg = if t.dark { t.sidebar_active } else { t.tab_active_bg };
        let active_pill_border = if t.dark {
            rgba(0xFFFFFF1C)
        } else {
            rgba((t.border << 8) | 0xA8)
        };
        let hover_pill_bg = if t.dark {
            rgba(0xFFFFFF10)
        } else {
            rgba(0x0000000A)
        };
        let sep_color = if t.dark {
            rgba(0xFFFFFF20)
        } else {
            rgba(0x00000022)
        };

        const TAB_MAX_W: f32 = 216.0;
        const TAB_MIN_W: f32 = 108.0;
        const SEP_W: f32 = 1.0;
        const TRACK_PAD: f32 = 2.5;

        let exiting_for_session: Vec<ExitingTab> = self
            .exiting_tabs
            .iter()
            .filter(|et| et.host_id == hid && et.session_id == sid)
            .cloned()
            .collect();
        let has_capsule = !windows.is_empty() || !exiting_for_session.is_empty();
        let tab_count = windows.len() + exiting_for_session.len();
        let sep_count = windows.len().saturating_sub(1);
        // Outer capsule grows with tab count up to `TAB_MAX_W` per tab, then shrinks uniformly
        // down to `TAB_MIN_W` per tab before horizontal scrolling engages.
        let ideal_track_w = tab_count as f32 * TAB_MAX_W
            + sep_count as f32 * SEP_W
            + TRACK_PAD * 2.0
            + 2.0;

        div()
            .h(px(bar_h))
            .w_full()
            .pl(px(if need_left_traffic_pad { 78.0 } else { 10.0 }))
            .pr(px(if is_windows { 0.0 } else { 10.0 }))
            .flex()
            .items_center()
            .gap(px(6.0))
            .when(!self.sidebar_open, |el| {
                el.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .mr(px(2.0))
                        .when(!cfg!(target_os = "macos"), |row| {
                            row.child(self.render_dino_menu_button("dino-app-menu-out", cx))
                        })
                        .child(
                            div()
                                .id("sidebar-toggle-out")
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
                                .on_click(cx.listener(|this, _, _, cx| this.toggle_sidebar(cx)))
                                .child(icon_sidebar(t.text_dim)),
                        )
                        .child(self.render_session_switcher_button(
                            Some((host, session, active_win_ref)),
                            cx,
                        )),
                )
            })
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .h_full()
                    .flex()
                    .items_center()
                    .when(show_horizontal_tabs && has_capsule, |el| {
                        el.child(
                            div()
                                .h(px(34.0))
                                .w(px(ideal_track_w))
                                .max_w_full()
                                .min_w(px(0.0))
                                .flex_shrink(1.0)
                                .p(px(TRACK_PAD))
                                .rounded(px(999.0))
                                .bg(track_bg)
                                .border_1()
                                .border_color(track_border)
                                .overflow_hidden()
                                .child(
                                    div()
                                        .id("horizontal-tabs")
                                        .size_full()
                                        .rounded(px(999.0))
                                        .overflow_x_scroll()
                                        .track_scroll(&self.tab_scroll_handle)
                                        .flex()
                                        .items_center()
                                        .children(windows.iter().enumerate().flat_map(|(idx, w)| {
                                            let wid = w.window_id.clone();
                                            let is_sel = sel_wid.as_deref() == Some(wid.as_str());
                                            let is_hov = hov_wid.as_deref() == Some(wid.as_str());
                                            let prev_is_sel = idx > 0
                                                && sel_wid.as_deref() == Some(windows[idx - 1].window_id.as_str());
                                            let prev_is_hov = idx > 0
                                                && hov_wid.as_deref() == Some(windows[idx - 1].window_id.as_str());
                                            let show_sep = idx > 0 && !is_sel && !prev_is_sel && !is_hov && !prev_is_hov;

                                            let rep_bid = representative_block(w, &host.blocks);
                                            let meta = rep_bid.as_deref().and_then(|id| host.blocks.get(id));
                                            let prog = program_name(meta);
                                            let title = window_title(w, meta);
                                            let (tab_primary, tab_subtitle) = split_window_title_parts(w, meta);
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
                                            let tab_ring = if is_sel { active_pill_bg } else { track_bg_rgb };
                                            let mut tab_top_state: Option<String> = None;
                                            let mut tab_top_rank = 0u8;
                                            let mut tab_any_working = false;
                                            let mut tab_has_unseen = false;
                                            for b in &term_blocks {
                                                if let Some(m) = host.blocks.get(&b.block_id) {
                                                    if let Some(st) = m.top_status() {
                                                        if st.state == "working" {
                                                            tab_any_working = true;
                                                        }
                                                        let r = status_rank(&st.state);
                                                        if r > tab_top_rank {
                                                            tab_top_rank = r;
                                                            tab_top_state = Some(st.state.clone());
                                                        }
                                                    }
                                                    let viewing_this = is_sel
                                                        && self.focused_block_id.as_deref() == Some(b.block_id.as_str());
                                                    if m.unseen && !viewing_this {
                                                        tab_has_unseen = true;
                                                    }
                                                }
                                            }
                                            let tab_icon_badge =
                                                resolve_icon_status_kind(tab_top_state.as_deref(), tab_has_unseen);

                                            let drag_tab = DragTab {
                                                host_id: hid.clone(),
                                                session_id: sid.clone(),
                                                window_id: wid.clone(),
                                                title: title.clone(),
                                                program: prog.clone(),
                                            };

                                            let wid_sel = wid.clone();
                                            let wid_hov = wid.clone();
                                            let wid_close = wid.clone();
                                            let hid_close = hid.clone();
                                            let sid_close = sid.clone();

                                            let hid_tab_chk = hid.clone();
                                            let sid_tab_chk = sid.clone();
                                            let wid_tab_chk = wid.clone();
                                            let wids_chk = ordered_wids.clone();
                                            let hid_tab_drop = hid.clone();
                                            let sid_tab_drop = sid.clone();
                                            let wid_tab_drop = wid.clone();
                                            let wids_drop = ordered_wids.clone();
                                            let hid_tab_ctx = hid.clone();
                                            let sid_tab_ctx = sid.clone();
                                            let wid_tab_ctx = wid.clone();
                                            let tab_custom_lbl = custom_window_label(w).unwrap_or("").to_string();
                                            let title_ctx = title.clone();
                                            let prog_ctx = prog.clone();
                                            let tab_drag_sub = lang.pick("Drop onto another tab to reorder", "拖到其他标签页或 + 以调整顺序");

                                            let hid_pane_chk = hid.clone();
                                            let sid_pane_chk = sid.clone();
                                            let wid_pane_chk = wid.clone();
                                            let hid_pane_drop = hid.clone();
                                            let sid_pane_drop = sid.clone();
                                            let wid_pane_drop = wid.clone();
                                            let anchor_bid = rep_bid.clone();
                                            let title_close = title.clone();
                                            let prog_close = prog.clone();
                                            let is_entering_tab = self
                                                .entering_windows
                                                .contains(&(hid.clone(), wid.clone()));
                                            let tab_group = SharedString::from(format!("tab-grp-{wid}"));
                                            let close_chip_bg = if is_sel { active_pill_bg } else { track_bg_rgb };

                                            let mut items: Vec<AnyElement> = Vec::with_capacity(2);
                                            if idx > 0 {
                                                items.push(
                                                    div()
                                                        .w(px(SEP_W))
                                                        .h(px(14.0))
                                                        .flex_shrink_0()
                                                        .rounded(px(1.0))
                                                        .bg(sep_color)
                                                        .opacity(if show_sep { 1.0 } else { 0.0 })
                                                        .into_any_element(),
                                                );
                                            }

                                            let tab_el = div()
                                                .id(SharedString::from(format!("tab-{wid}")))
                                                .group(tab_group.clone())
                                                .relative()
                                                .size_full()
                                                .px(px(10.0))
                                                .rounded(px(999.0))
                                                .overflow_hidden()
                                                .flex()
                                                .items_center()
                                                .gap(px(6.0))
                                                .cursor_pointer()
                                                .when(is_sel, |el| {
                                                    el.bg(rgb(active_pill_bg))
                                                        .border_1()
                                                        .border_color(active_pill_border)
                                                        .shadow_xs()
                                                })
                                                .when(!is_sel, |el| el.hover(move |s| s.bg(hover_pill_bg)))
                                                .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                                                    if *hovered {
                                                        if this.hovered_tab_id.as_deref() != Some(wid_hov.as_str()) {
                                                            this.hovered_tab_id = Some(wid_hov.clone());
                                                            cx.notify();
                                                        }
                                                    } else if this.hovered_tab_id.as_deref() == Some(wid_hov.as_str()) {
                                                        this.hovered_tab_id = None;
                                                        cx.notify();
                                                    }
                                                }))
                                                .on_drag(drag_tab, move |drag, _, _, cx| {
                                                    cx.new(|_| DragGhostView {
                                                        title: drag.title.clone().into(),
                                                        subtitle: tab_drag_sub.into(),
                                                        program: Some(drag.program.clone()),
                                                        theme: t,
                                                    })
                                                })
                                                .on_drop(cx.listener(move |this, drag: &DragTab, _, _| {
                                                    if drag.host_id != hid_tab_drop || drag.session_id != sid_tab_drop || drag.window_id == wid_tab_drop {
                                                        return;
                                                    }
                                                    if let Some(before) = compute_smart_reorder_before(&wids_drop, &drag.window_id, &wid_tab_drop) {
                                                        this.backend.send(HostCommand::MoveWindow {
                                                            host_id: hid_tab_drop.clone(),
                                                            session_id: sid_tab_drop.clone(),
                                                            window_id: drag.window_id.clone(),
                                                            before_window_id: before,
                                                        });
                                                    }
                                                }))
                                                .on_mouse_down(
                                                    MouseButton::Right,
                                                    cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                                                        cx.stop_propagation();
                                                        this.open_context_menu(
                                                            ev.position,
                                                            ContextMenuKind::Tab {
                                                                host_id: hid_tab_ctx.clone(),
                                                                session_id: sid_tab_ctx.clone(),
                                                                window_id: wid_tab_ctx.clone(),
                                                                current_label: tab_custom_lbl.clone(),
                                                                title: title_ctx.clone(),
                                                                program: prog_ctx.clone(),
                                                            },
                                                            cx,
                                                        );
                                                    }),
                                                )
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
                                                            this.mark_block_moved(hid_pane_drop.clone(), drag.block_id.clone(), cx);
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
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(move |this, _, window, cx| {
                                                        this.select_window(wid_sel.clone(), cx);
                                                        this.focus_active_terminal_after_switch(window, cx);
                                                    }),
                                                )
                                                .child(stacked_program_badges(
                                                    &pane_programs,
                                                    17.5,
                                                    tab_ring,
                                                    &t,
                                                    true,
                                                    tab_icon_badge,
                                                ))
                                                .child(
                                                    div()
                                                        .flex_1()
                                                        .min_w(px(0.0))
                                                        .overflow_hidden()
                                                        .flex()
                                                        .items_center()
                                                        .gap(px(4.5))
                                                        .child(
                                                            div()
                                                                .when(tab_subtitle.is_some(), |el| el.flex_shrink_0())
                                                                .when(tab_subtitle.is_none(), |el| el.min_w(px(0.0)).truncate())
                                                                .text_size(px(12.0))
                                                                .font_weight(if is_sel {
                                                                    FontWeight::SEMIBOLD
                                                                } else {
                                                                    FontWeight::MEDIUM
                                                                })
                                                                .text_color(rgb(if is_sel { t.text } else { t.text_dim }))
                                                                .child(tab_primary),
                                                        )
                                                        .when_some(tab_subtitle, |el, sub| {
                                                            el.child(
                                                                div()
                                                                    .flex_1()
                                                                    .min_w(px(0.0))
                                                                    .overflow_hidden()
                                                                    .truncate()
                                                                    .text_size(px(12.0))
                                                                    .font_weight(FontWeight::NORMAL)
                                                                    .text_color(rgb(t.text_faint))
                                                                    .child(sub),
                                                            )
                                                        }),
                                                )
                                                .when(pane_count > 4, |el| {
                                                    el.child(
                                                        div()
                                                            .flex_shrink_0()
                                                            .px(px(5.0))
                                                            .py(px(1.0))
                                                            .rounded(px(99.0))
                                                            .bg(rgb(t.sidebar_active))
                                                            .text_size(px(9.5))
                                                            .text_color(rgb(t.accent))
                                                            .child(format!("+{}", pane_count - 4)),
                                                    )
                                                })
                                                .when(tab_any_working, |el| {
                                                    let dots = div()
                                                        .flex_shrink_0()
                                                        .text_size(px(10.5))
                                                        .font_weight(FontWeight::BOLD)
                                                        .text_color(rgb(t.working))
                                                        .child("···");
                                                    el.child(dots.opacity(tab_work_alpha))
                                                })
                                                .child(
                                                    div()
                                                        .id(SharedString::from(format!("tab-close-{wid}")))
                                                        .absolute()
                                                        .right(px(5.0))
                                                        .top_0()
                                                        .bottom_0()
                                                        .my_auto()
                                                        .w(px(18.0))
                                                        .h(px(18.0))
                                                        .rounded(px(999.0))
                                                        .bg(rgb(close_chip_bg))
                                                        .opacity(0.0)
                                                        .group_hover(tab_group, |s| s.opacity(1.0))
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
                                                        .child(icon_close(t.text_dim, 10.5)),
                                                );

                                            let slot = div()
                                                .flex_1()
                                                .flex_basis(px(0.0))
                                                .min_w(px(TAB_MIN_W))
                                                .max_w(px(TAB_MAX_W))
                                                .h_full()
                                                .overflow_hidden()
                                                .drag_over::<DragTab>(move |style, drag, _, _| {
                                                    if drag.host_id == hid_tab_chk && drag.session_id == sid_tab_chk && drag.window_id != wid_tab_chk {
                                                        if should_insert_after(&wids_chk, &drag.window_id, &wid_tab_chk) {
                                                            style.border_r_2().border_color(rgb(t.accent))
                                                        } else {
                                                            style.border_l_2().border_color(rgb(t.accent))
                                                        }
                                                    } else {
                                                        style
                                                    }
                                                })
                                                .child(tab_el);

                                            if is_entering_tab {
                                                items.push(
                                                    slot.with_animation(
                                                        SharedString::from(format!("tab-in-{wid}")),
                                                        Animation::new(Duration::from_millis(190)).with_easing(ease_out_quint()),
                                                        |el, d| el.min_w(px(TAB_MIN_W * d)).max_w(px(TAB_MAX_W * d)).opacity(d),
                                                    )
                                                    .into_any_element(),
                                                );
                                            } else {
                                                items.push(slot.into_any_element());
                                            }
                                            items
                                        }))
                                        // Smoothly shrinking ghost tabs for recently closed windows
                                        .children(exiting_for_session.into_iter().map(|ex| {
                                            div()
                                                .h_full()
                                                .overflow_hidden()
                                                .flex_shrink_0()
                                                .child(
                                                    div()
                                                        .h_full()
                                                        .px(px(10.0))
                                                        .rounded(px(999.0))
                                                        .bg(hover_pill_bg)
                                                        .flex()
                                                        .items_center()
                                                        .gap(px(6.0))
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
                                        })),
                                ),
                        )
                    })
                    // Dedicated non-interactive titlebar drag spacer to the right of the tab capsule
                    // (never wraps interactive tabs or buttons so Windows WM_NCHITTEST never turns tab clicks into window drags)
                    .child(self.window_drag_spacer(cx).min_w(px(16.0))),
            )
            .when(phone_mode || show_horizontal_tabs || !self.sidebar_open, |el| {
                el.child(
                div()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .when(is_windows, |el| el.mr(px(4.0)))
                    .child({
                        let hid_new = hid.clone();
                        let sid_new = sid.clone();
                        let hid_drop = hid.clone();
                        let sid_drop = sid.clone();
                        let hid_chk = hid.clone();
                        let sid_chk = sid.clone();
                        let hid_tab_end_chk = hid.clone();
                        let sid_tab_end_chk = sid.clone();
                        let hid_tab_end_drop = hid.clone();
                        let sid_tab_end_drop = sid.clone();
                        div()
                            .id("new-tab-btn")
                            .w(px(28.0))
                            .h(px(28.0))
                            .rounded(px(999.0))
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .hover(move |s| s.bg(rgb(t.tab_hover_bg)))
                            .tooltip(hover_tooltip(
                                lang.pick("New Tab (or drop pane/tab here)", "新建标签页（也可拖入窗格或标签页）"),
                                sc_new_tab,
                                t,
                            ))
                            .drag_over::<DragTab>(move |style, drag, _, _| {
                                if drag.host_id == hid_tab_end_chk && drag.session_id == sid_tab_end_chk {
                                    style.border_l_2().border_color(rgb(t.accent))
                                } else {
                                    style
                                }
                            })
                            .on_drop(cx.listener(move |this, drag: &DragTab, _, _| {
                                if drag.host_id == hid_tab_end_drop && drag.session_id == sid_tab_end_drop {
                                    this.backend.send(HostCommand::MoveWindow {
                                        host_id: hid_tab_end_drop.clone(),
                                        session_id: sid_tab_end_drop.clone(),
                                        window_id: drag.window_id.clone(),
                                        before_window_id: None,
                                    });
                                }
                            }))
                            .drag_over::<DragPane>(move |style, drag, _, _| {
                                if drag.host_id == hid_chk && drag.session_id == sid_chk {
                                    style.bg(rgba(t.accent_soft)).border_1().border_color(rgb(t.accent))
                                } else {
                                    style
                                }
                            })
                            .on_drop(cx.listener(move |this, drag: &DragPane, _, cx| {
                                if drag.host_id == hid_drop && drag.session_id == sid_drop {
                                    this.mark_block_moved(hid_drop.clone(), drag.block_id.clone(), cx);
                                    this.pending_focus_new_window =
                                        Some((hid_drop.clone(), sid_drop.clone()));
                                    this.backend.send(HostCommand::BreakPaneToNewWindow {
                                        host_id: hid_drop.clone(),
                                        session_id: sid_drop.clone(),
                                        block_id: drag.block_id.clone(),
                                    });
                                }
                            }))
                            .on_mouse_down(
                                MouseButton::Right,
                                cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.shell_picker_open = !this.shell_picker_open;
                                    cx.notify();
                                }),
                            )
                            .on_click(cx.listener(move |this, _, _, _| {
                                let shell = this.default_shell_for_host(&hid_new);
                                this.pending_focus_new_window =
                                    Some((hid_new.clone(), sid_new.clone()));
                                this.backend.send(HostCommand::NewWindow {
                                    host_id: hid_new.clone(),
                                    session_id: sid_new.clone(),
                                    anchor_block_id: this.focused_block_id.clone(),
                                    shell,
                                });
                            }))
                            .child(icon_plus(t.text_dim, 14.5))
                    })
                    .child(
                        div()
                            .id("shell-picker-btn")
                            .w(px(20.0))
                            .h(px(28.0))
                            .rounded(px(999.0))
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .when(shell_picker_open, |el| el.bg(rgb(t.tab_hover_bg)))
                            .hover(move |s| s.bg(rgb(t.tab_hover_bg)))
                            .tooltip(hover_tooltip(
                                lang.pick("Choose Shell / WSL", "选择 Shell / WSL"),
                                None,
                                t,
                            ))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.shell_picker_open = !this.shell_picker_open;
                                cx.notify();
                            }))
                            .child(icon_arrow_down(
                                if shell_picker_open { t.text } else { t.text_dim },
                                11.5,
                            )),
                    )
                    .when(!phone_mode, |row| {
                        let hid_flt = hid.clone();
                        let sid_flt = sid.clone();
                        row.child(
                            div()
                                .id("new-float-btn")
                                .w(px(28.0))
                                .h(px(28.0))
                                .rounded(px(999.0))
                                .flex_shrink_0()
                                .flex()
                                .items_center()
                                .justify_center()
                                .cursor_pointer()
                                .hover(move |s| s.bg(rgb(t.tab_hover_bg)))
                                .tooltip(hover_tooltip(
                                    lang.pick("New Floating Pane", "新建悬浮窗格"),
                                    sc_new_float,
                                    t,
                                ))
                                .on_click(cx.listener(move |this, _, _, _| {
                                    let shell = this.default_shell_for_host(&hid_flt);
                                    this.pending_focus_new_block =
                                        Some((hid_flt.clone(), sid_flt.clone()));
                                    this.backend.send(HostCommand::NewFloatingPane {
                                        host_id: hid_flt.clone(),
                                        session_id: sid_flt.clone(),
                                        window_id: this.selected_window_id.clone(),
                                        anchor_block_id: this.focused_block_id.clone(),
                                        shell,
                                    });
                                }))
                                .child(icon_new_float(t.text_dim)),
                        )
                    })
                    .child(
                        div()
                            .id("phone-mode-toggle-btn")
                            .w(px(28.0))
                            .h(px(28.0))
                            .rounded(px(999.0))
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .when(phone_mode, |el| {
                                el.bg(rgba(t.accent_soft))
                                    .border_1()
                                    .border_color(rgba((t.accent << 8) | if t.dark { 0x66 } else { 0x55 }))
                            })
                            .hover(move |s| s.bg(rgb(t.tab_hover_bg)))
                            .tooltip(hover_tooltip(
                                if phone_mode {
                                    lang.pick("Desktop Mode", "桌面模式")
                                } else {
                                    lang.pick("Phone Mode", "手机模式")
                                },
                                None,
                                t,
                            ))
                            .on_click(cx.listener(|this, _, _, cx| this.toggle_phone_mode(cx)))
                            .child(if phone_mode {
                                icon_desktop_mode(t.accent).into_any_element()
                            } else {
                                icon_phone_mode(t.text_dim).into_any_element()
                            }),
                    ),
                )
            })
            .when(is_windows, |el| {
                el.child(render_windows_caption_controls(is_maximized, t, lang))
            })
    }

    // ---- Phone Mode Bottom Miniature Split-Pane Layout Frame Strip ----

    pub(super) fn render_phone_layout_bar(
        &mut self,
        host: &HostSnapshot,
        session: &SessionSummary,
        windows: &[WindowView],
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let t = self.theme;
        let lang = self.lang();
        let hid = host.config.id.clone();
        let sid = session.session_id.clone();
        let active_wid = self
            .selected_window_id
            .clone()
            .or_else(|| windows.first().map(|w| w.window_id.clone()))
            .unwrap_or_default();
        let active_bid = self.focused_block_id.clone().unwrap_or_default();
        let ordered = Self::ordered_session_panes(host, windows);
        let cur_idx = ordered
            .iter()
            .position(|(_, b)| *b == active_bid)
            .or_else(|| ordered.iter().position(|(w, _)| *w == active_wid))
            .unwrap_or(0);
        let total = ordered.len();
        let can_prev = cur_idx > 0;
        let can_next = cur_idx + 1 < total;

        let strip_bg = if t.dark {
            rgba((t.pane_bg << 8) | 0xB8)
        } else {
            rgba((t.sidebar_hover << 8) | 0xC8)
        };
        let strip_border = if t.dark {
            rgba(0xFFFFFF18)
        } else {
            rgba((t.border << 8) | 0x80)
        };

        let ordered_wids: Vec<String> = windows.iter().map(|w| w.window_id.clone()).collect();
        let hid_end_chk = hid.clone();
        let sid_end_chk = sid.clone();
        let hid_end_drop = hid.clone();
        let sid_end_drop = sid.clone();

        div()
            .id("phone-layout-frame-bar")
            .w_full()
            .h(px(44.0))
            .flex_shrink_0()
            .px(px(12.0))
            .pb(px(6.0))
            .flex()
            .items_center()
            .justify_center()
            .on_scroll(cx.listener(|this, ev: &ScrollEvent, _, cx| {
                if this.handle_phone_mode_scroll(ev, cx) {
                    cx.stop_propagation();
                }
            }))
            .child(
                div()
                    .max_w_full()
                    .h(px(36.0))
                    .px(px(6.0))
                    .rounded(px(12.0))
                    .bg(strip_bg)
                    .border_1()
                    .border_color(strip_border)
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        div()
                            .id("phone-pane-prev")
                            .w(px(24.0))
                            .h(px(24.0))
                            .rounded(px(7.0))
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .when(can_prev, |el| {
                                el.cursor_pointer()
                                    .hover(move |s| s.bg(rgb(t.tab_hover_bg)))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.step_phone_pane(-1, cx)
                                    }))
                            })
                            .tooltip(hover_tooltip(
                                lang.pick("Previous Pane", "上一个窗格"),
                                None,
                                t,
                            ))
                            .child(icon_chevron_left(
                                if can_prev { t.text } else { t.text_faint },
                                13.5,
                            )),
                    )
                    .child(
                        div()
                            .id("phone-frames-scroll")
                            .flex_1()
                            .min_w(px(0.0))
                            .overflow_x_scroll()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .children(windows.iter().map(|win| {
                                let is_active_win = win.window_id == active_wid;
                                self.render_phone_mini_window(
                                    host,
                                    &hid,
                                    &sid,
                                    win,
                                    &ordered_wids,
                                    is_active_win,
                                    &active_bid,
                                    cx,
                                )
                            }))
                            .when(windows.len() > 1, |row| {
                                row.child(
                                    div()
                                        .id("phone-frames-drop-end")
                                        .w(px(10.0))
                                        .h(px(28.0))
                                        .flex_shrink_0()
                                        .rounded(px(3.0))
                                        .drag_over::<DragTab>(move |style, drag, _, _| {
                                            if drag.host_id == hid_end_chk
                                                && drag.session_id == sid_end_chk
                                            {
                                                style.border_l_2().border_color(rgb(t.accent))
                                            } else {
                                                style
                                            }
                                        })
                                        .on_drop(cx.listener(move |this, drag: &DragTab, _, _| {
                                            if drag.host_id == hid_end_drop
                                                && drag.session_id == sid_end_drop
                                            {
                                                this.backend.send(HostCommand::MoveWindow {
                                                    host_id: hid_end_drop.clone(),
                                                    session_id: sid_end_drop.clone(),
                                                    window_id: drag.window_id.clone(),
                                                    before_window_id: None,
                                                });
                                            }
                                        })),
                                )
                            }),
                    )
                    .child(
                        div()
                            .id("phone-pane-next")
                            .w(px(24.0))
                            .h(px(24.0))
                            .rounded(px(7.0))
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .when(can_next, |el| {
                                el.cursor_pointer()
                                    .hover(move |s| s.bg(rgb(t.tab_hover_bg)))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.step_phone_pane(1, cx)
                                    }))
                            })
                            .tooltip(hover_tooltip(
                                lang.pick("Next Pane", "下一个窗格"),
                                None,
                                t,
                            ))
                            .child(icon_chevron_right(
                                if can_next { t.text } else { t.text_faint },
                                13.5,
                            )),
                    ),
            )
    }

    #[allow(clippy::too_many_arguments)]
    fn render_phone_mini_window(
        &self,
        host: &HostSnapshot,
        hid: &str,
        sid: &str,
        win: &WindowView,
        ordered_wids: &[String],
        is_active_window: bool,
        active_bid: &str,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let t = self.theme;
        let lang = self.lang();
        const INNER_W: f32 = 36.0;
        const INNER_H: f32 = 22.0;

        let rep_bid = representative_block(win, &host.blocks);
        let rep_meta = rep_bid.as_deref().and_then(|id| host.blocks.get(id));
        let drag_title = window_title(win, rep_meta);
        let drag_prog = program_name(rep_meta);
        let drag_tab = DragTab {
            host_id: hid.to_string(),
            session_id: sid.to_string(),
            window_id: win.window_id.clone(),
            title: drag_title,
            program: drag_prog,
        };
        let drag_sub = lang.pick("Drop onto another frame to reorder", "拖到其他布局框以调整顺序");

        let hid_chk = hid.to_string();
        let sid_chk = sid.to_string();
        let wid_chk = win.window_id.clone();
        let wids_chk = ordered_wids.to_vec();

        let hid_drop = hid.to_string();
        let sid_drop = sid.to_string();
        let wid_drop = win.window_id.clone();
        let wids_drop = ordered_wids.to_vec();

        let tiled_content: AnyElement = if let Some(layout) = win.tiled_layout() {
            self.render_mini_layout_node(
                host,
                hid,
                sid,
                &win.window_id,
                layout,
                INNER_W,
                INNER_H,
                is_active_window,
                active_bid,
                cx,
            )
        } else if let Some(bid) = representative_block(win, &host.blocks) {
            self.render_mini_pane_cell(
                host,
                hid,
                sid,
                &win.window_id,
                &bid,
                INNER_W,
                INNER_H,
                is_active_window,
                active_bid,
                cx,
            )
            .into_any_element()
        } else {
            div().w(px(INNER_W)).h(px(INNER_H)).into_any_element()
        };

        let floating_badge: Option<AnyElement> = win
            .floating_layers()
            .first()
            .and_then(|fl| fl.blocks.first())
            .map(|fb| {
                let fbid = fb.block_id.clone();
                let f_active = fbid == active_bid;
                let meta = host.blocks.get(&fbid);
                let is_agent = retty_core::agent_chat::detect_pane_agent(meta)
                    != retty_core::agent_chat::AgentKind::Unknown;
                let agent_violet = if t.dark { 0x9B6BFFu32 } else { 0x7C3AEDu32 };
                let f_base = if is_agent { agent_violet } else { t.accent };
                let f_fill = if f_active {
                    rgb(f_base)
                } else if is_agent {
                    rgba((f_base << 8) | 0x48)
                } else {
                    rgb(t.pane_bg)
                };
                let f_border = if f_active {
                    rgb(f_base)
                } else if is_agent {
                    rgba((f_base << 8) | 0xD8)
                } else {
                    rgba((t.text_dim << 8) | 0xCC)
                };
                let dot = mini_pane_status_color(meta, &t);
                let h_click = hid.to_string();
                let s_click = sid.to_string();
                let w_click = win.window_id.clone();
                let b_click = fbid.clone();
                let tip = block_title(meta);
                div()
                    .id(SharedString::from(format!("mini-float-{fbid}")))
                    .absolute()
                    .right(px(2.0))
                    .bottom(px(2.0))
                    .w(px(14.0))
                    .h(px(9.0))
                    .rounded(px(2.0))
                    .bg(f_fill)
                    .border_1()
                    .border_color(f_border)
                    .cursor_pointer()
                    .tooltip(hover_tooltip(tip, None, t))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.switch_phone_pane_animated(
                            h_click.clone(),
                            s_click.clone(),
                            w_click.clone(),
                            b_click.clone(),
                            cx,
                        );
                    }))
                    .when_some(dot, |el, col| {
                        el.child(
                            div()
                                .absolute()
                                .top(px(1.0))
                                .left(px(1.0))
                                .w(px(3.5))
                                .h(px(3.5))
                                .rounded(px(99.0))
                                .bg(rgb(col)),
                        )
                    })
                    .into_any_element()
            });

        let frame_bg = if is_active_window {
            rgba((t.sidebar_hover << 8) | 0xDC)
        } else {
            rgba(0x00000000)
        };
        let frame_border = if is_active_window {
            rgba((t.accent << 8) | 0x80)
        } else {
            rgba((t.border_subtle << 8) | 0xAA)
        };

        div()
            .id(SharedString::from(format!("mini-win-{}", win.window_id)))
            .relative()
            .flex_shrink_0()
            .p(px(3.0))
            .rounded(px(6.5))
            .bg(frame_bg)
            .border_1()
            .border_color(frame_border)
            .on_drag(drag_tab, move |drag, _, _, cx| {
                cx.new(|_| DragGhostView {
                    title: drag.title.clone().into(),
                    subtitle: drag_sub.into(),
                    program: Some(drag.program.clone()),
                    theme: t,
                })
            })
            .drag_over::<DragTab>(move |style, drag, _, _| {
                if drag.host_id == hid_chk
                    && drag.session_id == sid_chk
                    && drag.window_id != wid_chk
                {
                    if should_insert_after(&wids_chk, &drag.window_id, &wid_chk) {
                        style.border_r_2().border_color(rgb(t.accent))
                    } else {
                        style.border_l_2().border_color(rgb(t.accent))
                    }
                } else {
                    style
                }
            })
            .on_drop(cx.listener(move |this, drag: &DragTab, _, _| {
                if drag.host_id != hid_drop
                    || drag.session_id != sid_drop
                    || drag.window_id == wid_drop
                {
                    return;
                }
                if let Some(before) =
                    compute_smart_reorder_before(&wids_drop, &drag.window_id, &wid_drop)
                {
                    this.backend.send(HostCommand::MoveWindow {
                        host_id: hid_drop.clone(),
                        session_id: sid_drop.clone(),
                        window_id: drag.window_id.clone(),
                        before_window_id: before,
                    });
                }
            }))
            .child(
                div()
                    .relative()
                    .w(px(INNER_W))
                    .h(px(INNER_H))
                    .child(tiled_content)
                    .when_some(floating_badge, |el, fb| el.child(fb)),
            )
    }

    #[allow(clippy::too_many_arguments)]
    fn render_mini_layout_node(
        &self,
        host: &HostSnapshot,
        hid: &str,
        sid: &str,
        wid: &str,
        node: &LayoutNode,
        avail_w: f32,
        avail_h: f32,
        is_active_window: bool,
        active_bid: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if let Some(split) = &node.split {
            let is_horizontal = split.direction == "horizontal";
            let ratio = (split.ratio as f32).clamp(0.2, 0.8);
            const GAP: f32 = 1.5;
            if is_horizontal {
                let usable = (avail_w - GAP).max(4.0);
                let w1 = usable * ratio;
                let w2 = (usable - w1).max(2.0);
                let left = self.render_mini_layout_node(
                    host,
                    hid,
                    sid,
                    wid,
                    &split.before,
                    w1,
                    avail_h,
                    is_active_window,
                    active_bid,
                    cx,
                );
                let right = self.render_mini_layout_node(
                    host,
                    hid,
                    sid,
                    wid,
                    &split.after,
                    w2,
                    avail_h,
                    is_active_window,
                    active_bid,
                    cx,
                );
                div()
                    .w(px(avail_w))
                    .h(px(avail_h))
                    .flex()
                    .flex_row()
                    .gap(px(GAP))
                    .child(left)
                    .child(right)
                    .into_any_element()
            } else {
                let usable = (avail_h - GAP).max(4.0);
                let h1 = usable * ratio;
                let h2 = (usable - h1).max(2.0);
                let top = self.render_mini_layout_node(
                    host,
                    hid,
                    sid,
                    wid,
                    &split.before,
                    avail_w,
                    h1,
                    is_active_window,
                    active_bid,
                    cx,
                );
                let bottom = self.render_mini_layout_node(
                    host,
                    hid,
                    sid,
                    wid,
                    &split.after,
                    avail_w,
                    h2,
                    is_active_window,
                    active_bid,
                    cx,
                );
                div()
                    .w(px(avail_w))
                    .h(px(avail_h))
                    .flex()
                    .flex_col()
                    .gap(px(GAP))
                    .child(top)
                    .child(bottom)
                    .into_any_element()
            }
        } else if let Some(bid) = &node.block_id {
            self.render_mini_pane_cell(
                host,
                hid,
                sid,
                wid,
                bid,
                avail_w,
                avail_h,
                is_active_window,
                active_bid,
                cx,
            )
            .into_any_element()
        } else {
            div().w(px(avail_w)).h(px(avail_h)).into_any_element()
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_mini_pane_cell(
        &self,
        host: &HostSnapshot,
        hid: &str,
        sid: &str,
        wid: &str,
        bid: &str,
        w: f32,
        h: f32,
        is_active_window: bool,
        active_bid: &str,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let t = self.theme;
        let meta = host.blocks.get(bid);
        let is_active_pane = bid == active_bid;
        let is_agent = retty_core::agent_chat::detect_pane_agent(meta)
            != retty_core::agent_chat::AgentKind::Unknown;
        let agent_violet = if t.dark { 0x9B6BFFu32 } else { 0x7C3AEDu32 };

        let fill = if is_active_pane {
            rgb(if is_agent { agent_violet } else { t.accent })
        } else if is_agent {
            rgba((agent_violet << 8) | if is_active_window { 0x58 } else { 0x38 })
        } else if is_active_window {
            rgba((t.text_dim << 8) | 0x3A)
        } else {
            rgba((t.text_faint << 8) | 0x26)
        };

        let border = if is_active_pane {
            rgb(if is_agent { agent_violet } else { t.accent })
        } else if is_agent {
            rgba((agent_violet << 8) | if is_active_window { 0xD8 } else { 0x9E })
        } else if is_active_window {
            rgba((t.text_dim << 8) | 0x8C)
        } else {
            rgba((t.text_faint << 8) | 0x66)
        };

        let dot = mini_pane_status_color(meta, &t);
        let tip = block_title(meta);
        let h_click = hid.to_string();
        let s_click = sid.to_string();
        let w_click = wid.to_string();
        let b_click = bid.to_string();

        div()
            .id(SharedString::from(format!("mini-pane-{wid}-{bid}")))
            .relative()
            .w(px(w))
            .h(px(h))
            .rounded(px(2.5))
            .bg(fill)
            .border_1()
            .border_color(border)
            .cursor_pointer()
            .hover(move |s| s.border_color(rgb(t.accent)))
            .tooltip(hover_tooltip(tip, None, t))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.switch_phone_pane_animated(
                    h_click.clone(),
                    s_click.clone(),
                    w_click.clone(),
                    b_click.clone(),
                    cx,
                );
            }))
            .when_some(dot, |el, col| {
                el.child(
                    div()
                        .absolute()
                        .top(px(1.5))
                        .left(px(1.5))
                        .w(px(4.0))
                        .h(px(4.0))
                        .rounded(px(99.0))
                        .bg(rgb(col)),
                )
            })
    }
}

fn mini_pane_status_color(meta: Option<&BlockMeta>, t: &Theme) -> Option<u32> {
    let m = meta?;
    if let Some(st) = m.top_status() {
        return match st.state.as_str() {
            "blocked" => Some(t.blocked),
            "error" => Some(t.error),
            "working" => Some(t.working),
            "done" if m.unseen => Some(t.online),
            _ => None,
        };
    }
    if m.unseen {
        Some(t.accent)
    } else {
        None
    }
}

/// Native Windows 11 Minimize / Maximize-Restore / Close caption controls wired to `WindowControlArea`
/// (enabling Windows 11 Snap Layouts on Maximize hover and native caption hit-testing).
pub(super) fn render_windows_caption_controls(is_maximized: bool, t: Theme, lang: Lang) -> impl IntoElement {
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
