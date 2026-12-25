use super::*;

impl WorkspaceView {
    // ---- Level 1: Rex macOS-style Left Sidebar (Hosts & Sessions) ----

    pub(super) fn render_sidebar(
        &mut self,
        is_fullscreen: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let t = self.theme;
        let selected_hid = self.selected_host_id.clone();
        let selected_sid = self.selected_session_id.clone();
        let selected_wid = self.selected_window_id.clone();
        let vertical_tabs = self.config.vertical_tabs;
        let waiting_open = self.waiting_open;
        let git_popover_open = self.git_popover_open;
        let pinned_panel = self.pinned_sidebar_panel;
        let eye_pinned = pinned_panel == Some(PinnedSidebarPanel::Waiting);
        let git_pinned = pinned_panel == Some(PinnedSidebarPanel::Git);
        let has_git_repos = self.snapshots.iter().any(|h| !h.git_repos.is_empty());
        let action_menu_open = self.action_menu_open;
        let snapshots = self.snapshots.clone();
        let target_open = self.sidebar_open;
        let anim_id = SharedString::from(format!("sidebar-slide-{}", self.sidebar_anim_gen));
        let filter_query = self.sidebar_filter_query.clone();
        let has_filter_query = !filter_query.trim().is_empty();
        let filter_focused = self.is_sidebar_filter_focused(window, cx);
        let window_visible = window.is_visible();
        let sidebar_anim_visible =
            self.should_animate(window) && target_open && pinned_panel.is_none();
        let sidebar_work_alpha = if sidebar_anim_visible {
            let delta = self.anim_phase(1200);
            0.35 + 0.65 * (delta * std::f32::consts::TAU).sin().abs()
        } else {
            0.65
        };
        let show_filter_bar = self.sidebar_filter_hovered || filter_focused || has_filter_query;
        if show_filter_bar != self.sidebar_filter_was_shown {
            self.sidebar_filter_was_shown = show_filter_bar;
            self.sidebar_filter_anim_gen = self.sidebar_filter_anim_gen.wrapping_add(1);
        }
        let filter_anim_gen = self.sidebar_filter_anim_gen;

        let mut attentions: Vec<(String, String, String, String, String, BlockMeta)> = Vec::new();
        let mut any_active_agent = false;
        for h in snapshots.iter() {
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

        let lang = self.lang();
        let sc_sidebar = self.shortcut_hint(AppAction::ToggleSidebar);
        let sc_waiting = self.shortcut_hint(AppAction::ShowWaiting);
        let sc_action = self.shortcut_hint(AppAction::ActionMenu);
        let sc_settings = self.shortcut_hint(AppAction::OpenSettings);
        let sc_hosts = self.shortcut_hint(AppAction::ManageHosts);
        let sc_new_tab = self.shortcut_hint(AppAction::NewTab);
        let sc_new_float = self.shortcut_hint(AppAction::NewFloatingPane);
        let sc_close_tab = self.shortcut_hint(AppAction::CloseTab);

        let pinned_border = rgba((t.accent << 8) | if t.dark { 0x88 } else { 0x70 });

        // Filter NEEDS YOU attention items when a sidebar filter query is active (Sessions mode)
        let filtered_attentions: Vec<(String, String, String, String, String, BlockMeta)> =
            if has_filter_query && pinned_panel.is_none() {
                let tokens: Vec<String> = filter_query
                    .split_whitespace()
                    .map(|tok| tok.to_ascii_lowercase())
                    .filter(|tok| !tok.is_empty())
                    .collect();
                attentions
                    .into_iter()
                    .filter(|(_, _, _, _, host_lbl, meta)| {
                        let hay = format!(
                            "{} {} {} {}",
                            host_lbl,
                            block_title(Some(meta)),
                            program_name(Some(meta)),
                            meta.pwd.as_deref().unwrap_or("")
                        )
                        .to_ascii_lowercase();
                        tokens.iter().all(|tok| hay.contains(tok.as_str()))
                    })
                    .collect()
            } else {
                attentions
            };

        let mut visible_hosts: Vec<(&HostSnapshot, Vec<&SessionSummary>)> = Vec::with_capacity(snapshots.len());
        if pinned_panel.is_none() {
            for host in snapshots.iter() {
                if has_filter_query {
                    let matched: Vec<&SessionSummary> = host
                        .sessions
                        .iter()
                        .filter(|s| session_matches_filter(host, s, &filter_query))
                        .collect();
                    let host_label_matches = filter_query
                        .split_whitespace()
                        .all(|tok| host.config.label.to_ascii_lowercase().contains(&tok.to_ascii_lowercase()));
                    if !matched.is_empty() || (host.sessions.is_empty() && host_label_matches) {
                        visible_hosts.push((host, matched));
                    }
                } else {
                    let all: Vec<&SessionSummary> = host.sessions.iter().collect();
                    visible_hosts.push((host, all));
                }
            }
        }
        let no_session_matches =
            has_filter_query && filtered_attentions.is_empty() && visible_hosts.is_empty();

        let main_sidebar_body: AnyElement = match pinned_panel {
            Some(PinnedSidebarPanel::Waiting) => {
                self.render_pinned_waiting_sidebar(&filter_query, cx).into_any_element()
            }
            Some(PinnedSidebarPanel::Git) => {
                self.render_pinned_git_sidebar(&filter_query, cx).into_any_element()
            }
            None => div()
                .id("sidebar-scroll")
                .flex_1()
                .overflow_y_scroll()
                .pl(px(10.0))
                .pr(px(0.0))
                .py(px(4.0))
                .flex()
                .flex_col()
                .gap(px(2.0))
                .when(no_session_matches, |el| {
                    el.child(
                        div()
                            .py(px(28.0))
                            .px(px(12.0))
                            .flex()
                            .flex_col()
                            .items_center()
                            .gap(px(4.0))
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(t.text_dim))
                                    .child(lang.pick("No matching sessions", "没有匹配的会话")),
                            )
                            .child(
                                div()
                                    .text_size(px(10.5))
                                    .text_color(rgb(t.text_faint))
                                    .child(lang.pick("Press Esc to clear filter", "按 Esc 清空过滤")),
                            ),
                    )
                })
                .when(!filtered_attentions.is_empty(), |el| {
                    el.child(
                        div()
                            .px(px(8.0))
                            .pt(px(2.0))
                            .pb(px(4.0))
                            .text_size(px(10.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(t.blocked))
                            .child(format!(
                                "{} · {}",
                                lang.pick("NEEDS YOU", "等待处理"),
                                filtered_attentions.len()
                            )),
                    )
                    .children(filtered_attentions.into_iter().map(|(hid, sid, wid, bid, host_lbl, meta)| {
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
                .children(visible_hosts.into_iter().enumerate().map(|(idx, (host, filtered_sessions))| {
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
                    // Auto-expand collapsed hosts while filtering so matches are immediately visible
                    let is_collapsed = !has_filter_query && self.collapsed_hosts.contains(&hid);
                    let is_collapsing = !has_filter_query && self.collapsing_hosts.contains(&hid);
                    let expand_gen = self.host_expand_gen.get(&hid).copied().unwrap_or(0);
                    let collapsed_session_count = filtered_sessions.len();
                    let sessions_to_show: Vec<&SessionSummary> = if is_collapsed && !is_collapsing {
                        Vec::new()
                    } else {
                        filtered_sessions
                    };
                    let host_group = SharedString::from(format!("host-hdr-{hid}"));
                    let hid_toggle = hid.clone();
                    let hid_end_chk = hid.clone();
                    let hid_end_drop = hid.clone();
                    let vertical_tab_rows: usize = if vertical_tabs {
                        sessions_to_show
                            .iter()
                            .map(|s| {
                                let s_collapsed = !has_filter_query
                                    && self
                                        .collapsed_sessions
                                        .contains(&(hid.clone(), s.session_id.clone()));
                                if !s_collapsed {
                                    host.views
                                        .get(&s.session_id)
                                        .map(|v| v.windows.len().max(1))
                                        .unwrap_or(1)
                                } else {
                                    0
                                }
                            })
                            .sum()
                    } else {
                        0
                    };
                    let est_list_h = ((sessions_to_show.len().max(1) as f32) * 34.0
                        + (vertical_tab_rows as f32) * 35.0
                        + 12.0)
                        .max(44.0);
                    let session_rows_el = div()
                        .flex()
                        .flex_col()
                        .when(!is_collapsed && host.sessions.is_empty() && host.status != ConnStatus::Online, |el| {
                            let msg = host
                                .error
                                .clone()
                                .unwrap_or_else(|| lang.pick("Connecting…", "正在连接…").to_string());
                            let is_missing_server = host
                                .error
                                .as_deref()
                                .is_some_and(retty_core::state::host::is_server_not_installed_error);
                            let host_for_guide = host.clone();
                            let hid_guide = hid.clone();
                            el.child(
                                div()
                                    .px(px(10.0))
                                    .py(px(3.0))
                                    .flex()
                                    .flex_col()
                                    .gap(px(4.0))
                                    .child(
                                        div()
                                            .text_size(px(11.0))
                                            .text_color(rgb(if host.status == ConnStatus::Offline { t.blocked } else { t.text_faint }))
                                            .truncate()
                                            .child(msg),
                                    )
                                    .when(is_missing_server, |col| {
                                        col.child(
                                            div()
                                                .flex()
                                                .items_start()
                                                .child(
                                                    div()
                                                        .id(SharedString::from(format!("sidebar-install-guide-{hid_guide}")))
                                                        .px(px(7.0))
                                                        .py(px(2.5))
                                                        .rounded(px(5.0))
                                                        .bg(rgba((t.accent << 8) | if t.dark { 0x28 } else { 0x1A }))
                                                        .border_1()
                                                        .border_color(rgba((t.accent << 8) | 0x55))
                                                        .text_size(px(10.5))
                                                        .font_weight(FontWeight::MEDIUM)
                                                        .text_color(rgb(t.accent))
                                                        .cursor_pointer()
                                                        .hover(move |s| s.bg(rgba((t.accent << 8) | 0x38)))
                                                        .on_click(cx.listener(move |this, _, _, cx| {
                                                            this.open_server_install_guide_for_host(&host_for_guide, cx);
                                                        }))
                                                        .child(lang.pick("Install Guide ↗", "安装指南 ↗")),
                                                ),
                                        )
                                    }),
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
                            let active_wid_for_session = if is_sel {
                                self.selected_window_id.as_deref()
                            } else {
                                view.and_then(|v| v.active_window_id.as_deref())
                            };
                            let mut session_icon_candidates: Vec<SessionIconCandidate> = Vec::new();
                            let mut session_any_working = false;
                            let mut session_has_unseen = false;
                            if let Some(v) = view {
                                for w in &v.windows {
                                    let win_is_active = active_wid_for_session
                                        .map(|aid| aid == w.window_id)
                                        .unwrap_or(false);
                                    let win_focused_bid = if is_sel && win_is_active {
                                        self.focused_block_id
                                            .as_deref()
                                            .or(w.focused_block_id.as_deref())
                                    } else {
                                        w.focused_block_id.as_deref()
                                    };
                                    let blocks = w.terminal_blocks();
                                    let single = blocks.len() == 1;
                                    for b in blocks {
                                        let meta = host.blocks.get(&b.block_id);
                                        let mut block_unseen = false;
                                        if let Some(m) = meta {
                                            if m.top_status().map(|s| s.state.as_str()) == Some("working") {
                                                session_any_working = true;
                                            }
                                            let viewing_this = is_sel
                                                && win_is_active
                                                && self.focused_block_id.as_deref() == Some(b.block_id.as_str());
                                            if m.unseen && !viewing_this {
                                                session_has_unseen = true;
                                                block_unseen = true;
                                            }
                                        }
                                        let st = meta.and_then(|m| m.primary_status());
                                        let status_priority = match st.map(|s| s.state.as_str()) {
                                            Some("blocked") => 5,
                                            Some("error") => 4,
                                            Some("working") => 3,
                                            _ if block_unseen => 2,
                                            Some("done" | "idle") => 1,
                                            _ => 0,
                                        };
                                        let last_activity_ms = meta
                                            .map(|m| m.status_updated_ms().max(m.last_activity_ms))
                                            .unwrap_or(0);
                                        let is_active = win_is_active
                                            && (single || win_focused_bid == Some(b.block_id.as_str()));
                                        session_icon_candidates.push(SessionIconCandidate {
                                            program: program_name(meta),
                                            status_priority,
                                            last_activity_ms,
                                            is_active,
                                        });
                                    }
                                }
                            }
                            let session_icon_badge =
                                resolve_icon_status_kind(top_state.as_deref(), session_has_unseen);
                            let sel_pill_bg = if t.dark { t.sidebar_active } else { t.tab_active_bg };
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
                            let hid_ctx = hid.clone();
                            let sid_ctx = sid.clone();
                            let lbl_ctx = label.clone();
                            let hid_drop = hid.clone();
                            let sid_drop = sid.clone();
                            let sids_drop = session_ids.clone();
                            let sids_chk = session_ids.clone();
                            let hid_check = hid.clone();
                            let sid_check = sid.clone();
                            let ctx_git_repo: Option<(String, String)> = host
                                .session_git_repos(&sid)
                                .first()
                                .map(|r| (r.repo_root.clone(), r.repo_name.clone()));
                            let is_entering = self.entering_sessions.contains(&(hid.clone(), sid.clone()));
                            let drag_sub = lang.pick("Drop to reorder session", "拖动以调整会话顺序");

                            let sync_tag = session.sync_tag.clone();
                            let exiting_tabs_for_session: Vec<ExitingTab> = if vertical_tabs {
                                self.exiting_tabs
                                    .iter()
                                    .filter(|e| e.host_id == hid && e.session_id == sid)
                                    .cloned()
                                    .collect()
                            } else {
                                Vec::new()
                            };
                            let is_sess_collapsed = vertical_tabs
                                && !has_filter_query
                                && self.collapsed_sessions.contains(&(hid.clone(), sid.clone()));
                            let show_vertical_tabs_for_session = vertical_tabs && !is_sess_collapsed;
                            let sess_group = SharedString::from(format!("sess-grp-{hid}-{sid}"));
                            let hid_new_tab = hid.clone();
                            let sid_new_tab = sid.clone();
                            let hid_new_tab_pchk = hid.clone();
                            let sid_new_tab_pchk = sid.clone();
                            let hid_new_tab_pdrop = hid.clone();
                            let sid_new_tab_pdrop = sid.clone();
                            let hid_new_tab_tchk = hid.clone();
                            let sid_new_tab_tchk = sid.clone();
                            let hid_new_tab_tdrop = hid.clone();
                            let sid_new_tab_tdrop = sid.clone();
                            let hid_new_flt = hid.clone();
                            let sid_new_flt = sid.clone();
                            let sc_new_tab_tip = sc_new_tab.clone();
                            let sc_new_float_tip = sc_new_float.clone();
                            let sc_close_tab_tip = sc_close_tab.clone();
                            let hid_sess_toggle = hid.clone();
                            let sid_sess_toggle = sid.clone();
                            let hid_empty_nt = hid.clone();
                            let sid_empty_nt = sid.clone();

                            let session_block: AnyElement = if vertical_tabs {
                                // Flat vertical-tab mode (matching Desktop's airy ungrouped pill look):
                                // Top Host header -> flat text Session header -> full-width pill Tab rows.
                                let flat_sess_hdr = div()
                                    .id(SharedString::from(format!("sess-{hid}-{sid}")))
                                    .group(sess_group.clone())
                                    .h(px(26.0))
                                    .mt(px(4.0))
                                    .px(px(10.0))
                                    .rounded(px(7.0))
                                    .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                    .when(!subtitle.is_empty(), |el| {
                                        el.tooltip(hover_tooltip(subtitle, None, t))
                                    })
                                    .cursor_pointer()
                                    .flex()
                                    .items_center()
                                    .gap(px(5.0))
                                    .on_drag(drag_payload, move |drag, _, _, cx| {
                                        cx.new(|_| DragGhostView {
                                            title: drag.label.clone().into(),
                                            subtitle: drag_sub.into(),
                                            program: None,
                                            theme: t,
                                        })
                                    })
                                    .drag_over::<DragSession>(move |style, drag, _, _| {
                                        if drag.host_id == hid_check && drag.session_id != sid_check {
                                            if should_insert_after(&sids_chk, &drag.session_id, &sid_check) {
                                                style.border_b_2().border_color(rgb(t.accent))
                                            } else {
                                                style.border_t_2().border_color(rgb(t.accent))
                                            }
                                        } else {
                                            style
                                        }
                                    })
                                    .on_drop(cx.listener(move |this, drag: &DragSession, _, _| {
                                        if drag.host_id != hid_drop || drag.session_id == sid_drop {
                                            return;
                                        }
                                        if let Some(before) = compute_smart_reorder_before(
                                            &sids_drop,
                                            &drag.session_id,
                                            &sid_drop,
                                        ) {
                                            this.backend.send(HostCommand::MoveSession {
                                                host_id: hid_drop.clone(),
                                                session_id: drag.session_id.clone(),
                                                before_session_id: before,
                                            });
                                        }
                                    }))
                                    .on_mouse_down(
                                        MouseButton::Right,
                                        cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                                            cx.stop_propagation();
                                            this.open_context_menu(
                                                ev.position,
                                                ContextMenuKind::Session {
                                                    host_id: hid_ctx.clone(),
                                                    session_id: sid_ctx.clone(),
                                                    current_label: lbl_ctx.clone(),
                                                    git_repo: ctx_git_repo.clone(),
                                                },
                                                cx,
                                            );
                                        }),
                                    )
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        let key = (hid_sess_toggle.clone(), sid_sess_toggle.clone());
                                        if !this.collapsed_sessions.remove(&key) {
                                            this.collapsed_sessions.insert(key);
                                        }
                                        cx.notify();
                                    }))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w(px(0.0))
                                            .overflow_hidden()
                                            .text_size(px(11.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(rgb(t.text_dim))
                                            .truncate()
                                            .child(label),
                                    )
                                    .when_some(sync_tag, |el, tag| {
                                        el.child(
                                            div()
                                                .flex_shrink_0()
                                                .h(px(14.0))
                                                .px(px(4.0))
                                                .rounded(px(4.0))
                                                .bg(rgba((t.accent << 8) | 0x16))
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .text_size(px(9.0))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(rgb(t.accent))
                                                .opacity(0.88)
                                                .child(tag),
                                        )
                                    })
                                    .when(session_any_working && is_sess_collapsed, |el| {
                                        let dots = div()
                                            .flex_shrink_0()
                                            .w(px(14.0))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .text_size(px(10.5))
                                            .font_weight(FontWeight::BOLD)
                                            .text_color(rgb(t.working))
                                            .child("···");
                                        el.child(dots.opacity(sidebar_work_alpha))
                                    })
                                    .when(is_sess_collapsed && win_count > 0, |el| {
                                        el.child(
                                            div()
                                                .flex_shrink_0()
                                                .min_w(px(18.0))
                                                .h(px(16.0))
                                                .px(px(4.5))
                                                .rounded(px(99.0))
                                                .bg(rgb(t.sidebar_hover))
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .text_size(px(9.5))
                                                .text_color(rgb(t.text_faint))
                                                .child(format!("{win_count}")),
                                        )
                                    })
                                    .child(
                                        div()
                                            .flex_shrink_0()
                                            .flex()
                                            .items_center()
                                            .gap(px(2.0))
                                            .when(is_sel, |el| {
                                                el.child(
                                                    div()
                                                        .id(SharedString::from(format!(
                                                            "vtab-new-float-{hid_new_flt}-{sid_new_flt}"
                                                        )))
                                                        .w(px(19.0))
                                                        .h(px(19.0))
                                                        .rounded(px(5.0))
                                                        .opacity(0.65)
                                                        .group_hover(sess_group.clone(), |s| {
                                                            s.opacity(1.0)
                                                        })
                                                        .flex()
                                                        .items_center()
                                                        .justify_center()
                                                        .cursor_pointer()
                                                        .hover(move |s| s.bg(rgb(t.sidebar_active)))
                                                        .tooltip(hover_tooltip(
                                                            lang.pick(
                                                                "New Floating Pane",
                                                                "新建悬浮窗格",
                                                            ),
                                                            sc_new_float_tip.clone(),
                                                            t,
                                                        ))
                                                        .on_mouse_down(
                                                            MouseButton::Left,
                                                            |_, _, cx| cx.stop_propagation(),
                                                        )
                                                        .on_click(cx.listener(
                                                            move |this, _, _, _| {
                                                                let shell = this
                                                                    .default_shell_for_host(
                                                                        &hid_new_flt,
                                                                    );
                                                                this.pending_focus_new_block =
                                                                    Some((
                                                                        hid_new_flt.clone(),
                                                                        sid_new_flt.clone(),
                                                                    ));
                                                                this.backend.send(
                                                                    HostCommand::NewFloatingPane {
                                                                        host_id: hid_new_flt.clone(),
                                                                        session_id: sid_new_flt
                                                                            .clone(),
                                                                        window_id: this
                                                                            .selected_window_id
                                                                            .clone(),
                                                                        anchor_block_id: this
                                                                            .focused_block_id
                                                                            .clone(),
                                                                        shell,
                                                                    },
                                                                );
                                                            },
                                                        ))
                                                        .child(icon_new_float(t.text_dim)),
                                                )
                                            })
                                            .child(
                                                div()
                                                    .id(SharedString::from(format!(
                                                        "vtab-new-tab-{hid_new_tab}-{sid_new_tab}"
                                                    )))
                                                    .w(px(19.0))
                                                    .h(px(19.0))
                                                    .rounded(px(5.0))
                                                    .opacity(0.65)
                                                    .group_hover(sess_group.clone(), |s| s.opacity(1.0))
                                                    .flex()
                                                    .items_center()
                                                    .justify_center()
                                                    .cursor_pointer()
                                                    .hover(move |s| s.bg(rgb(t.sidebar_active)))
                                                    .tooltip(hover_tooltip(
                                                        lang.pick(
                                                            "New Tab (right-click for shell)",
                                                            "新建标签页（右键选择 Shell）",
                                                        ),
                                                        sc_new_tab_tip.clone(),
                                                        t,
                                                    ))
                                                    .drag_over::<DragTab>(move |style, drag, _, _| {
                                                        if drag.host_id == hid_new_tab_tchk
                                                            && drag.session_id == sid_new_tab_tchk
                                                        {
                                                            style
                                                                .bg(rgba(t.accent_soft))
                                                                .border_1()
                                                                .border_color(rgb(t.accent))
                                                        } else {
                                                            style
                                                        }
                                                    })
                                                    .on_drop(cx.listener(
                                                        move |this, drag: &DragTab, _, _| {
                                                            if drag.host_id == hid_new_tab_tdrop
                                                                && drag.session_id
                                                                    == sid_new_tab_tdrop
                                                            {
                                                                this.backend.send(
                                                                    HostCommand::MoveWindow {
                                                                        host_id: hid_new_tab_tdrop
                                                                            .clone(),
                                                                        session_id:
                                                                            sid_new_tab_tdrop
                                                                                .clone(),
                                                                        window_id: drag
                                                                            .window_id
                                                                            .clone(),
                                                                        before_window_id: None,
                                                                    },
                                                                );
                                                            }
                                                        },
                                                    ))
                                                    .drag_over::<DragPane>(
                                                        move |style, drag, _, _| {
                                                            if drag.host_id == hid_new_tab_pchk
                                                                && drag.session_id
                                                                    == sid_new_tab_pchk
                                                            {
                                                                style
                                                                    .bg(rgba(t.accent_soft))
                                                                    .border_1()
                                                                    .border_color(rgb(t.accent))
                                                            } else {
                                                                style
                                                            }
                                                        },
                                                    )
                                                    .on_drop(cx.listener(
                                                        move |this, drag: &DragPane, _, cx| {
                                                            if drag.host_id == hid_new_tab_pdrop
                                                                && drag.session_id
                                                                    == sid_new_tab_pdrop
                                                            {
                                                                this.mark_block_moved(
                                                                    hid_new_tab_pdrop.clone(),
                                                                    drag.block_id.clone(),
                                                                    cx,
                                                                );
                                                                this.pending_focus_new_window =
                                                                    Some((
                                                                        hid_new_tab_pdrop.clone(),
                                                                        sid_new_tab_pdrop.clone(),
                                                                    ));
                                                                this.backend.send(
                                                                    HostCommand::BreakPaneToNewWindow {
                                                                        host_id: hid_new_tab_pdrop
                                                                            .clone(),
                                                                        session_id:
                                                                            sid_new_tab_pdrop
                                                                                .clone(),
                                                                        block_id: drag
                                                                            .block_id
                                                                            .clone(),
                                                                    },
                                                                );
                                                            }
                                                        },
                                                    ))
                                                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                                        cx.stop_propagation()
                                                    })
                                                    .on_mouse_down(
                                                        MouseButton::Right,
                                                        cx.listener(|this, _, _, cx| {
                                                            cx.stop_propagation();
                                                            this.shell_picker_open =
                                                                !this.shell_picker_open;
                                                            cx.notify();
                                                        }),
                                                    )
                                                    .on_click(cx.listener(move |this, _, _, _| {
                                                        let shell =
                                                            this.default_shell_for_host(&hid_new_tab);
                                                        this.pending_focus_new_window = Some((
                                                            hid_new_tab.clone(),
                                                            sid_new_tab.clone(),
                                                        ));
                                                        this.backend.send(HostCommand::NewWindow {
                                                            host_id: hid_new_tab.clone(),
                                                            session_id: sid_new_tab.clone(),
                                                            anchor_block_id: this
                                                                .focused_block_id
                                                                .clone(),
                                                            shell,
                                                        });
                                                    }))
                                                    .child(icon_plus(t.text_dim, 12.0)),
                                            )
                                            .child(
                                                div()
                                                    .w(px(19.0))
                                                    .h(px(19.0))
                                                    .rounded(px(5.0))
                                                    .flex()
                                                    .items_center()
                                                    .justify_center()
                                                    .opacity(0.72)
                                                    .group_hover(sess_group.clone(), |s| s.opacity(1.0))
                                                    .child(if is_sess_collapsed {
                                                        icon_chevron_right(t.text_dim, 12.5)
                                                            .into_any_element()
                                                    } else {
                                                        icon_arrow_down(t.text_dim, 12.5)
                                                            .into_any_element()
                                                    }),
                                            ),
                                    );

                                let windows = view.map(|v| v.windows.as_slice()).unwrap_or(&[]);
                                let ordered_wids: Vec<String> =
                                    windows.iter().map(|w| w.window_id.clone()).collect();
                                let hid_vtab_end_chk = hid.clone();
                                let sid_vtab_end_chk = sid.clone();
                                let hid_vtab_end_drop = hid.clone();
                                let sid_vtab_end_drop = sid.clone();

                                let tabs_el = div()
                                    .mb(px(3.0))
                                    .flex()
                                    .flex_col()
                                    .when(windows.is_empty() && exiting_tabs_for_session.is_empty(), |el| {
                                        el.child(
                                            div()
                                                .id(SharedString::from(format!(
                                                    "vtab-empty-{hid_empty_nt}-{sid_empty_nt}"
                                                )))
                                                .h(px(30.0))
                                                .my(px(1.5))
                                                .px(px(10.0))
                                                .rounded(px(999.0))
                                                .cursor_pointer()
                                                .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                                .flex()
                                                .items_center()
                                                .gap(px(7.0))
                                                .on_click(cx.listener(move |this, _, window, cx| {
                                                    this.select_session(
                                                        hid_empty_nt.clone(),
                                                        sid_empty_nt.clone(),
                                                        cx,
                                                    );
                                                    this.focus_active_terminal_after_switch(
                                                        window, cx,
                                                    );
                                                }))
                                                .child(icon_plus(t.text_faint, 12.0))
                                                .child(
                                                    div()
                                                        .text_size(px(12.0))
                                                        .text_color(rgb(t.text_faint))
                                                        .child(lang.pick("New Tab", "新建标签页")),
                                                ),
                                        )
                                    })
                                    .children(windows.iter().enumerate().map(|(w_idx, w)| {
                                        let wid = w.window_id.clone();
                                        let is_tab_sel = is_sel
                                            && (selected_wid.as_deref() == Some(wid.as_str())
                                                || (selected_wid.is_none() && w_idx == 0));
                                        let rep_bid = representative_block(w, &host.blocks);
                                        let meta = rep_bid
                                            .as_deref()
                                            .and_then(|id| host.blocks.get(id));
                                        let prog = program_name(meta);
                                        let title = window_title(w, meta);
                                        let (tab_primary, tab_subtitle) =
                                            split_window_title_parts(w, meta);
                                        let term_blocks = w.terminal_blocks();
                                        let mut tab_icon_candidates: Vec<SessionIconCandidate> =
                                            Vec::with_capacity(term_blocks.len());
                                        let mut tab_top_state: Option<String> = None;
                                        let mut tab_top_rank = 0u8;
                                        let mut tab_any_working = false;
                                        let mut tab_has_unseen = false;
                                        let single_pane = term_blocks.len() == 1;
                                        for b in &term_blocks {
                                            let bm = host.blocks.get(&b.block_id);
                                            let mut block_unseen = false;
                                            if let Some(m) = bm {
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
                                                let viewing_this = is_tab_sel
                                                    && self.focused_block_id.as_deref()
                                                        == Some(b.block_id.as_str());
                                                if m.unseen && !viewing_this {
                                                    tab_has_unseen = true;
                                                    block_unseen = true;
                                                }
                                            }
                                            let st = bm.and_then(|m| m.primary_status());
                                            let status_priority =
                                                match st.map(|s| s.state.as_str()) {
                                                    Some("blocked") => 5,
                                                    Some("error") => 4,
                                                    Some("working") => 3,
                                                    _ if block_unseen => 2,
                                                    Some("done" | "idle") => 1,
                                                    _ => 0,
                                                };
                                            let last_activity_ms = bm
                                                .map(|m| {
                                                    m.status_updated_ms().max(m.last_activity_ms)
                                                })
                                                .unwrap_or(0);
                                            let is_active = single_pane
                                                || rep_bid.as_deref()
                                                    == Some(b.block_id.as_str());
                                            tab_icon_candidates.push(SessionIconCandidate {
                                                program: program_name(bm),
                                                status_priority,
                                                last_activity_ms,
                                                is_active,
                                            });
                                        }
                                        let tab_icon_badge = resolve_icon_status_kind(
                                            tab_top_state.as_deref(),
                                            tab_has_unseen,
                                        );
                                        let drag_tab = DragTab {
                                            host_id: hid.clone(),
                                            session_id: sid.clone(),
                                            window_id: wid.clone(),
                                            title: title.clone(),
                                            program: prog.clone(),
                                        };
                                        let hid_sel = hid.clone();
                                        let sid_sel = sid.clone();
                                        let wid_sel = wid.clone();
                                        let hid_close = hid.clone();
                                        let sid_close = sid.clone();
                                        let wid_close = wid.clone();
                                        let title_close = title.clone();
                                        let prog_close = prog.clone();
                                        let hid_tchk = hid.clone();
                                        let sid_tchk = sid.clone();
                                        let wid_tchk = wid.clone();
                                        let wids_tchk = ordered_wids.clone();
                                        let hid_tdrop = hid.clone();
                                        let sid_tdrop = sid.clone();
                                        let wid_tdrop = wid.clone();
                                        let wids_tdrop = ordered_wids.clone();
                                        let hid_tctx = hid.clone();
                                        let sid_tctx = sid.clone();
                                        let wid_tctx = wid.clone();
                                        let tab_custom_lbl =
                                            custom_window_label(w).unwrap_or("").to_string();
                                        let title_ctx = title.clone();
                                        let prog_ctx = prog.clone();
                                        let hid_pchk = hid.clone();
                                        let sid_pchk = sid.clone();
                                        let wid_pchk = wid.clone();
                                        let hid_pdrop = hid.clone();
                                        let sid_pdrop = sid.clone();
                                        let wid_pdrop = wid.clone();
                                        let anchor_bid = rep_bid.clone();
                                        let is_entering_tab = self
                                            .entering_windows
                                            .contains(&(hid.clone(), wid.clone()));
                                        let vtab_group =
                                            SharedString::from(format!("vtab-grp-{hid}-{wid}"));
                                        let tab_drag_sub = lang.pick(
                                            "Drop onto another tab to reorder",
                                            "拖到其他标签页以调整顺序",
                                        );

                                        let tab_row = div()
                                            .id(SharedString::from(format!("vtab-{hid}-{wid}")))
                                            .group(vtab_group.clone())
                                            .relative()
                                            .w_full()
                                            .h(px(32.0))
                                            .my(px(1.5))
                                            .px(px(10.0))
                                            .rounded(px(999.0))
                                            .border_1()
                                            .when(is_tab_sel, |el| {
                                                el.bg(rgb(sel_pill_bg))
                                                    .border_color(rgb(t.border_subtle))
                                                    .shadow_xs()
                                            })
                                            .when(!is_tab_sel, |el| {
                                                el.border_color(rgba(0x00000000))
                                                    .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                            })
                                            .cursor_pointer()
                                            .flex()
                                            .items_center()
                                            .gap(px(8.0))
                                            .on_drag(drag_tab, move |drag, _, _, cx| {
                                                cx.new(|_| DragGhostView {
                                                    title: drag.title.clone().into(),
                                                    subtitle: tab_drag_sub.into(),
                                                    program: Some(drag.program.clone()),
                                                    theme: t,
                                                })
                                            })
                                            .drag_over::<DragTab>(move |style, drag, _, _| {
                                                if drag.host_id == hid_tchk
                                                    && drag.session_id == sid_tchk
                                                    && drag.window_id != wid_tchk
                                                {
                                                    if should_insert_after(
                                                        &wids_tchk,
                                                        &drag.window_id,
                                                        &wid_tchk,
                                                    ) {
                                                        style
                                                            .border_b_2()
                                                            .border_color(rgb(t.accent))
                                                    } else {
                                                        style
                                                            .border_t_2()
                                                            .border_color(rgb(t.accent))
                                                    }
                                                } else {
                                                    style
                                                }
                                            })
                                            .on_drop(cx.listener(
                                                move |this, drag: &DragTab, _, _| {
                                                    if drag.host_id != hid_tdrop
                                                        || drag.session_id != sid_tdrop
                                                        || drag.window_id == wid_tdrop
                                                    {
                                                        return;
                                                    }
                                                    if let Some(before) =
                                                        compute_smart_reorder_before(
                                                            &wids_tdrop,
                                                            &drag.window_id,
                                                            &wid_tdrop,
                                                        )
                                                    {
                                                        this.backend.send(
                                                            HostCommand::MoveWindow {
                                                                host_id: hid_tdrop.clone(),
                                                                session_id: sid_tdrop.clone(),
                                                                window_id: drag.window_id.clone(),
                                                                before_window_id: before,
                                                            },
                                                        );
                                                    }
                                                },
                                            ))
                                            .drag_over::<DragPane>(move |style, drag, _, _| {
                                                if drag.host_id == hid_pchk
                                                    && drag.session_id == sid_pchk
                                                    && drag.source_window_id != wid_pchk
                                                {
                                                    style
                                                        .bg(rgba(t.accent_soft))
                                                        .border_1()
                                                        .border_color(rgb(t.accent))
                                                } else {
                                                    style
                                                }
                                            })
                                            .on_drop(cx.listener(
                                                move |this, drag: &DragPane, _, cx| {
                                                    if drag.host_id != hid_pdrop
                                                        || drag.session_id != sid_pdrop
                                                        || drag.source_window_id == wid_pdrop
                                                    {
                                                        return;
                                                    }
                                                    if let Some(anchor) = anchor_bid.clone() {
                                                        if anchor != drag.block_id {
                                                            this.mark_block_moved(
                                                                hid_pdrop.clone(),
                                                                drag.block_id.clone(),
                                                                cx,
                                                            );
                                                            this.backend.send(
                                                                HostCommand::MoveBlock {
                                                                    host_id: hid_pdrop.clone(),
                                                                    session_id: sid_pdrop.clone(),
                                                                    block_id: drag.block_id.clone(),
                                                                    anchor_block_id: anchor,
                                                                    direction: "horizontal".into(),
                                                                    side: "after".into(),
                                                                },
                                                            );
                                                            this.focus_pane(
                                                                hid_pdrop.clone(),
                                                                sid_pdrop.clone(),
                                                                wid_pdrop.clone(),
                                                                drag.block_id.clone(),
                                                                cx,
                                                            );
                                                        }
                                                    }
                                                },
                                            ))
                                            .on_mouse_down(
                                                MouseButton::Right,
                                                cx.listener(
                                                    move |this, ev: &MouseDownEvent, _, cx| {
                                                        cx.stop_propagation();
                                                        this.open_context_menu(
                                                            ev.position,
                                                            ContextMenuKind::Tab {
                                                                host_id: hid_tctx.clone(),
                                                                session_id: sid_tctx.clone(),
                                                                window_id: wid_tctx.clone(),
                                                                current_label: tab_custom_lbl
                                                                    .clone(),
                                                                title: title_ctx.clone(),
                                                                program: prog_ctx.clone(),
                                                            },
                                                            cx,
                                                        );
                                                    },
                                                ),
                                            )
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                if this.selected_host_id.as_deref()
                                                    != Some(hid_sel.as_str())
                                                    || this.selected_session_id.as_deref()
                                                        != Some(sid_sel.as_str())
                                                {
                                                    this.select_session(
                                                        hid_sel.clone(),
                                                        sid_sel.clone(),
                                                        cx,
                                                    );
                                                }
                                                this.select_window(wid_sel.clone(), cx);
                                                this.focus_active_terminal_after_switch(window, cx);
                                            }))
                                            .child(vertical_session_badges(
                                                &tab_icon_candidates,
                                                &t,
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
                                                            .min_w(px(0.0))
                                                            .truncate()
                                                            .when(tab_subtitle.is_none(), |el| {
                                                                el.flex_1()
                                                            })
                                                            .text_size(px(12.5))
                                                            .font_weight(if is_tab_sel {
                                                                FontWeight::MEDIUM
                                                            } else {
                                                                FontWeight::NORMAL
                                                            })
                                                            .text_color(rgb(if is_tab_sel {
                                                                t.text
                                                            } else {
                                                                t.text_dim
                                                            }))
                                                            .child(tab_primary),
                                                    )
                                                    .when_some(tab_subtitle, |el, sub| {
                                                        el.child(
                                                            div()
                                                                .flex_1()
                                                                .min_w(px(0.0))
                                                                .overflow_hidden()
                                                                .truncate()
                                                                .text_size(px(11.5))
                                                                .font_weight(FontWeight::NORMAL)
                                                                .text_color(rgb(t.text_faint))
                                                                .child(sub),
                                                        )
                                                    }),
                                            )
                                            .when(tab_any_working, |el| {
                                                el.child(
                                                    div()
                                                        .flex_shrink_0()
                                                        .w(px(16.0))
                                                        .flex()
                                                        .items_center()
                                                        .justify_center()
                                                        .text_size(px(11.0))
                                                        .font_weight(FontWeight::BOLD)
                                                        .text_color(rgb(t.working))
                                                        .opacity(sidebar_work_alpha)
                                                        .child("···"),
                                                )
                                            })
                                            .child(
                                                div()
                                                    .id(SharedString::from(format!(
                                                        "vtab-close-{hid_close}-{wid_close}"
                                                    )))
                                                    .absolute()
                                                    .right(px(8.0))
                                                    .top(px(5.0))
                                                    .w(px(20.0))
                                                    .h(px(20.0))
                                                    .rounded(px(99.0))
                                                    .bg(rgb(if is_tab_sel {
                                                        sel_pill_bg
                                                    } else {
                                                        t.sidebar_hover
                                                    }))
                                                    .opacity(0.0)
                                                    .group_hover(vtab_group.clone(), |s| {
                                                        s.opacity(1.0)
                                                    })
                                                    .flex()
                                                    .items_center()
                                                    .justify_center()
                                                    .cursor_pointer()
                                                    .hover(move |s| s.bg(rgb(t.sidebar_active)))
                                                    .tooltip(hover_tooltip(
                                                        lang.pick("Close Tab", "关闭标签页"),
                                                        sc_close_tab_tip.clone(),
                                                        t,
                                                    ))
                                                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                                        cx.stop_propagation()
                                                    })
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
                                                    .child(icon_close(t.text_faint, 10.5)),
                                            );

                                        if is_entering_tab {
                                            div()
                                                .overflow_hidden()
                                                .child(tab_row)
                                                .with_animation(
                                                    SharedString::from(format!(
                                                        "vtab-in-{hid}-{wid}"
                                                    )),
                                                    Animation::new(Duration::from_millis(190))
                                                        .with_easing(ease_out_quint()),
                                                    |el, d| el.max_h(px(35.0 * d)).opacity(d),
                                                )
                                                .into_any_element()
                                        } else {
                                            tab_row.into_any_element()
                                        }
                                    }))
                                    .children(exiting_tabs_for_session.into_iter().map(|ex| {
                                        div()
                                            .overflow_hidden()
                                            .child(
                                                div()
                                                    .h(px(32.0))
                                                    .my(px(1.5))
                                                    .px(px(10.0))
                                                    .rounded(px(999.0))
                                                    .flex()
                                                    .items_center()
                                                    .gap(px(8.0))
                                                    .child(vertical_session_badges(
                                                        &[SessionIconCandidate {
                                                            program: ex.program,
                                                            status_priority: 0,
                                                            last_activity_ms: 0,
                                                            is_active: true,
                                                        }],
                                                        &t,
                                                        None,
                                                    ))
                                                    .child(
                                                        div()
                                                            .flex_1()
                                                            .min_w(px(0.0))
                                                            .text_size(px(12.5))
                                                            .text_color(rgb(t.text_dim))
                                                            .truncate()
                                                            .child(ex.title),
                                                    ),
                                            )
                                            .with_animation(
                                                SharedString::from(format!(
                                                    "vtab-out-{}-{}",
                                                    ex.host_id, ex.window_id
                                                )),
                                                Animation::new(Duration::from_millis(170))
                                                    .with_easing(ease_out_quint()),
                                                |el, d| {
                                                    el.max_h(px(35.0 * (1.0 - d))).opacity(1.0 - d)
                                                },
                                            )
                                    }))
                                    .when(windows.len() > 1, |el| {
                                        el.child(
                                            div()
                                                .id(SharedString::from(format!(
                                                    "vtab-end-{hid}-{sid}"
                                                )))
                                                .h(px(4.0))
                                                .w_full()
                                                .rounded(px(2.0))
                                                .drag_over::<DragTab>(move |style, drag, _, _| {
                                                    if drag.host_id == hid_vtab_end_chk
                                                        && drag.session_id == sid_vtab_end_chk
                                                    {
                                                        style
                                                            .border_t_2()
                                                            .border_color(rgb(t.accent))
                                                    } else {
                                                        style
                                                    }
                                                })
                                                .on_drop(cx.listener(
                                                    move |this, drag: &DragTab, _, _| {
                                                        if drag.host_id == hid_vtab_end_drop
                                                            && drag.session_id == sid_vtab_end_drop
                                                        {
                                                            this.backend.send(
                                                                HostCommand::MoveWindow {
                                                                    host_id: hid_vtab_end_drop
                                                                        .clone(),
                                                                    session_id: sid_vtab_end_drop
                                                                        .clone(),
                                                                    window_id: drag
                                                                        .window_id
                                                                        .clone(),
                                                                    before_window_id: None,
                                                                },
                                                            );
                                                        }
                                                    },
                                                )),
                                        )
                                    });

                                div()
                                    .flex()
                                    .flex_col()
                                    .child(flat_sess_hdr)
                                    .when(show_vertical_tabs_for_session, |el| el.child(tabs_el))
                                    .into_any_element()
                            } else {
                                div()
                                    .id(SharedString::from(format!("sess-{hid}-{sid}")))
                                    .group(sess_group.clone())
                                    .h(px(32.0))
                                    .my(px(2.0))
                                    .px(px(10.0))
                                    .rounded(px(999.0))
                                    .border_1()
                                    .when(is_sel, |el| {
                                        el.bg(rgb(sel_pill_bg))
                                            .border_color(rgb(t.border_subtle))
                                            .shadow_xs()
                                    })
                                    .when(!is_sel, |el| {
                                        el.border_color(rgba(0x00000000))
                                            .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                    })
                                    .when(!subtitle.is_empty(), |el| {
                                        el.tooltip(hover_tooltip(subtitle, None, t))
                                    })
                                    .cursor_pointer()
                                    .flex()
                                    .items_center()
                                    .gap(px(8.0))
                                    .on_drag(drag_payload, move |drag, _, _, cx| {
                                        cx.new(|_| DragGhostView {
                                            title: drag.label.clone().into(),
                                            subtitle: drag_sub.into(),
                                            program: None,
                                            theme: t,
                                        })
                                    })
                                    .drag_over::<DragSession>(move |style, drag, _, _| {
                                        if drag.host_id == hid_check && drag.session_id != sid_check {
                                            if should_insert_after(&sids_chk, &drag.session_id, &sid_check) {
                                                style.border_b_2().border_color(rgb(t.accent))
                                            } else {
                                                style.border_t_2().border_color(rgb(t.accent))
                                            }
                                        } else {
                                            style
                                        }
                                    })
                                    .on_drop(cx.listener(move |this, drag: &DragSession, _, _| {
                                        if drag.host_id != hid_drop || drag.session_id == sid_drop {
                                            return;
                                        }
                                        if let Some(before) = compute_smart_reorder_before(
                                            &sids_drop,
                                            &drag.session_id,
                                            &sid_drop,
                                        ) {
                                            this.backend.send(HostCommand::MoveSession {
                                                host_id: hid_drop.clone(),
                                                session_id: drag.session_id.clone(),
                                                before_session_id: before,
                                            });
                                        }
                                    }))
                                    .on_mouse_down(
                                        MouseButton::Right,
                                        cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                                            cx.stop_propagation();
                                            this.open_context_menu(
                                                ev.position,
                                                ContextMenuKind::Session {
                                                    host_id: hid_ctx.clone(),
                                                    session_id: sid_ctx.clone(),
                                                    current_label: lbl_ctx.clone(),
                                                    git_repo: ctx_git_repo.clone(),
                                                },
                                                cx,
                                            );
                                        }),
                                    )
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.select_session(
                                            hid_click.clone(),
                                            sid_click.clone(),
                                            cx,
                                        );
                                        this.focus_active_terminal_after_switch(window, cx);
                                    }))
                                    .child(vertical_session_badges(
                                        &session_icon_candidates,
                                        &t,
                                        session_icon_badge,
                                    ))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w(px(0.0))
                                            .overflow_hidden()
                                            .text_size(px(12.5))
                                            .font_weight(if is_sel {
                                                FontWeight::MEDIUM
                                            } else {
                                                FontWeight::NORMAL
                                            })
                                            .text_color(rgb(if is_sel { t.text } else { t.text_dim }))
                                            .truncate()
                                            .child(label),
                                    )
                                    .when_some(sync_tag, |el, tag| {
                                        el.child(
                                            div()
                                                .flex_shrink_0()
                                                .h(px(15.0))
                                                .px(px(4.5))
                                                .rounded(px(4.0))
                                                .bg(if is_sel {
                                                    rgba((t.accent << 8) | 0x24)
                                                } else {
                                                    rgba((t.accent << 8) | 0x14)
                                                })
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .text_size(px(9.0))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(rgb(t.accent))
                                                .opacity(0.88)
                                                .child(tag),
                                        )
                                    })
                                    .when(session_any_working, |el| {
                                        let dots = div()
                                            .flex_shrink_0()
                                            .w(px(16.0))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .text_size(px(11.0))
                                            .font_weight(FontWeight::BOLD)
                                            .text_color(rgb(t.working))
                                            .child("···");
                                        el.child(dots.opacity(sidebar_work_alpha))
                                    })
                                    .when(win_count > 0, |el| {
                                        el.child(
                                            div()
                                                .flex_shrink_0()
                                                .min_w(px(24.0))
                                                .h(px(18.0))
                                                .px(px(5.0))
                                                .rounded(px(99.0))
                                                .bg(rgb(if is_sel {
                                                    t.sidebar_bg
                                                } else {
                                                    t.sidebar_hover
                                                }))
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .text_size(px(10.0))
                                                .text_color(rgb(t.text_faint))
                                                .child(format!("{win_count}")),
                                        )
                                    })
                                    .into_any_element()
                            };

                            if is_entering {
                                div()
                                    .overflow_hidden()
                                    .child(session_block)
                                    .with_animation(
                                        SharedString::from(format!("sess-in-{hid}-{sid}")),
                                        Animation::new(Duration::from_millis(200)).with_easing(ease_out_quint()),
                                        |el, d| el.max_h(px(36.0 * d)).opacity(d),
                                    )
                                    .into_any_element()
                            } else {
                                session_block
                            }
                        }))
                        // Smoothly collapsing ghost rows for recently removed sessions
                        .when(!has_filter_query && !is_collapsed && !is_collapsing, |el| {
                            el.children(
                                self.exiting_sessions
                                    .iter()
                                    .filter(|e| e.host_id == hid)
                                    .cloned()
                                    .map(|ex| {
                                        div()
                                            .overflow_hidden()
                                            .child(
                                                div()
                                                    .h(px(32.0))
                                                    .my(px(2.0))
                                                    .px(px(10.0))
                                                    .rounded(px(999.0))
                                                    .flex()
                                                    .items_center()
                                                    .gap(px(8.0))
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
                                                |el, d| el.max_h(px(36.0 * (1.0 - d))).opacity(1.0 - d),
                                            )
                                    }),
                            )
                        })
                        // Trailing drop zone so a session can always be dragged directly to the very end
                        .when(!has_filter_query && host.sessions.len() > 1, |el| {
                            el.child(
                                div()
                                    .id(SharedString::from(format!("sess-end-{hid}")))
                                    .h(px(3.0))
                                    .w_full()
                                    .rounded(px(2.0))
                                    .drag_over::<DragSession>(move |style, drag, _, _| {
                                        if drag.host_id == hid_end_chk {
                                            style.border_t_2().border_color(rgb(t.accent))
                                        } else {
                                            style
                                        }
                                    })
                                    .on_drop(cx.listener(move |this, drag: &DragSession, _, _| {
                                        if drag.host_id == hid_end_drop {
                                            this.backend.send(HostCommand::MoveSession {
                                                host_id: hid_end_drop.clone(),
                                                session_id: drag.session_id.clone(),
                                                before_session_id: None,
                                            });
                                        }
                                    })),
                            )
                        });

                    let animated_sessions: Option<AnyElement> = if is_collapsed && !is_collapsing {
                        None
                    } else if is_collapsing {
                        Some(
                            div()
                                .overflow_hidden()
                                .child(session_rows_el)
                                .with_animation(
                                    SharedString::from(format!("host-collapse-{hid}-{expand_gen}")),
                                    Animation::new(Duration::from_millis(190)).with_easing(ease_out_quint()),
                                    move |el, d| el.max_h(px(est_list_h * (1.0 - d))).opacity(1.0 - d),
                                )
                                .into_any_element(),
                        )
                    } else if expand_gen > 0 && !has_filter_query {
                        Some(
                            div()
                                .overflow_hidden()
                                .child(session_rows_el)
                                .with_animation(
                                    SharedString::from(format!("host-expand-{hid}-{expand_gen}")),
                                    Animation::new(Duration::from_millis(210)).with_easing(ease_out_quint()),
                                    move |el, d| el.max_h(px(est_list_h * d)).opacity(d),
                                )
                                .into_any_element(),
                        )
                    } else {
                        Some(session_rows_el.into_any_element())
                    };

                    div()
                        .flex()
                        .flex_col()
                        .when(idx > 0, |el| el.mt(px(5.0)))
                        .child(
                            div()
                                .id(SharedString::from(format!("host-row-{hid}")))
                                .group(host_group.clone())
                                .h(px(26.0))
                                .pl(px(11.0))
                                .pr(px(11.0))
                                .rounded(px(8.0))
                                .cursor_pointer()
                                .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.toggle_host_collapsed(hid_toggle.clone(), cx);
                                }))
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(px(6.0))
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
                                                .w(px(28.0))
                                                .flex_shrink_0()
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .child(host_icon_el),
                                        )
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
                                        })
                                        .when(host.using_backup && host.status == ConnStatus::Online, |el| {
                                            el.child(
                                                div()
                                                    .flex_shrink_0()
                                                    .px(px(5.0))
                                                    .py(px(0.5))
                                                    .rounded(px(4.0))
                                                    .bg(rgba((t.working << 8) | if t.dark { 0x26 } else { 0x1A }))
                                                    .text_size(px(9.5))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(rgb(t.working))
                                                    .child(lang.pick("Backup", "备用")),
                                            )
                                        })
                                        .when((is_collapsed || is_collapsing) && collapsed_session_count > 0, |el| {
                                            el.child(
                                                div()
                                                    .flex_shrink_0()
                                                    .px(px(5.0))
                                                    .py(px(0.5))
                                                    .rounded(px(99.0))
                                                    .bg(rgb(t.sidebar_hover))
                                                    .text_size(px(9.5))
                                                    .text_color(rgb(t.text_faint))
                                                    .child(format!("{collapsed_session_count}")),
                                            )
                                        }),
                                )
                                .child({
                                    let hid_btn = hid.clone();
                                    let is_online = host.status == ConnStatus::Online;
                                    let metrics_style =
                                        retty_core::config::HostMetricsStyle::from_str_lossy(
                                            &self.config.host_metrics_style,
                                        );
                                    let metrics_opt = if is_online
                                        && metrics_style != retty_core::config::HostMetricsStyle::Off
                                    {
                                        host.metrics.clone()
                                    } else {
                                        None
                                    };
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
                                    let action_btn = div()
                                        .id(SharedString::from(format!("host-act-{hid}")))
                                        .flex_shrink_0()
                                        .w(px(if metrics_opt.is_some() { 20.0 } else { 24.0 }))
                                        .h(px(20.0))
                                        .rounded(px(6.0))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .cursor_pointer()
                                        .when(is_online, |el| {
                                            el.opacity(0.0)
                                                .group_hover(host_group.clone(), |s| s.opacity(1.0))
                                        })
                                        .hover(move |s| s.bg(rgb(t.sidebar_active)))
                                        .tooltip(hover_tooltip(tip_text, None, t))
                                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            if is_online {
                                                this.expand_host(hid_btn.clone(), cx);
                                                let shell = this.default_shell_for_host(&hid_btn);
                                                this.pending_focus_new_session = Some(hid_btn.clone());
                                                this.backend.send(HostCommand::NewSession {
                                                    host_id: hid_btn.clone(),
                                                    label: None,
                                                    shell,
                                                });
                                            } else {
                                                this.backend.send(HostCommand::Reconnect {
                                                    host_id: hid_btn.clone(),
                                                });
                                            }
                                        }))
                                        .child(if is_online {
                                            icon_plus(t.text_faint, 12.5).into_any_element()
                                        } else {
                                            icon_refresh(t.text_faint, 12.5).into_any_element()
                                        });

                                    let mut right_row = div()
                                        .flex_shrink_0()
                                        .flex()
                                        .items_center()
                                        .gap(px(
                                            if metrics_style
                                                == retty_core::config::HostMetricsStyle::Bars
                                            {
                                                2.0
                                            } else {
                                                5.0
                                            },
                                        ))
                                        .child(action_btn);

                                    if let Some(m) = metrics_opt {
                                        let heat_color = |pct: u8| -> u32 {
                                            if pct >= 85 {
                                                t.error
                                            } else if pct >= 60 {
                                                t.blocked
                                            } else {
                                                t.online
                                            }
                                        };
                                        let cpu_pct = m.cpu_percent.min(100);
                                        let mem_pct = m.mem_percent.min(100);
                                        let cpu_col = heat_color(cpu_pct);
                                        let mem_col = heat_color(mem_pct);
                                        let track_rgba = if t.dark { 0xFFFFFF1F } else { 0x00000018 };
                                        let tip_head = format!(
                                            "{host_lbl_tip} · CPU {cpu_pct}% · MEM {mem_pct}%"
                                        );
                                        let tip_detail =
                                            retty_core::host_metrics::format_host_metrics_detail(
                                                &m,
                                                matches!(lang, Lang::Zh),
                                            );

                                        let meter_el: AnyElement = match metrics_style {
                                            retty_core::config::HostMetricsStyle::Bars => {
                                                let bar_h = 15.0_f32;
                                                let cpu_h = ((cpu_pct as f32 / 100.0) * bar_h).max(2.0);
                                                let mem_h = ((mem_pct as f32 / 100.0) * bar_h).max(2.0);
                                                div()
                                                    .id(SharedString::from(format!("host-metrics-{hid}")))
                                                    .flex_shrink_0()
                                                    .w(px(24.0))
                                                    .py(px(2.0))
                                                    .flex()
                                                    .items_center()
                                                    .justify_center()
                                                    .gap(px(2.5))
                                                    .tooltip(hover_tooltip(tip_head, Some(tip_detail), t))
                                                    .child(
                                                        div()
                                                            .w(px(4.0))
                                                            .h(px(bar_h))
                                                            .rounded(px(99.0))
                                                            .bg(rgba(track_rgba))
                                                            .overflow_hidden()
                                                            .flex()
                                                            .flex_col()
                                                            .justify_end()
                                                            .child(
                                                                div()
                                                                    .w_full()
                                                                    .h(px(cpu_h))
                                                                    .rounded(px(99.0))
                                                                    .bg(rgb(cpu_col)),
                                                            ),
                                                    )
                                                    .child(
                                                        div()
                                                            .w(px(4.0))
                                                            .h(px(bar_h))
                                                            .rounded(px(99.0))
                                                            .bg(rgba(track_rgba))
                                                            .overflow_hidden()
                                                            .flex()
                                                            .flex_col()
                                                            .justify_end()
                                                            .child(
                                                                div()
                                                                    .w_full()
                                                                    .h(px(mem_h))
                                                                    .rounded(px(99.0))
                                                                    .bg(rgb(mem_col)),
                                                            ),
                                                    )
                                                    .into_any_element()
                                            }
                                            retty_core::config::HostMetricsStyle::Ring => {
                                                let make_ring = |pct: u8, col: u32, lbl: &'static str| {
                                                    let clamped = pct.min(100);
                                                    div()
                                                        .relative()
                                                        .w(px(15.0))
                                                        .h(px(15.0))
                                                        .flex_shrink_0()
                                                        .flex()
                                                        .items_center()
                                                        .justify_center()
                                                        .child(
                                                            gpui::canvas(
                                                                |_, _, _| (),
                                                                move |bounds, _, window, _| {
                                                                    let cx = f32::from(bounds.origin.x)
                                                                        + f32::from(bounds.size.width) * 0.5;
                                                                    let cy = f32::from(bounds.origin.y)
                                                                        + f32::from(bounds.size.height) * 0.5;
                                                                    let rad = (f32::from(bounds.size.width)
                                                                        .min(f32::from(bounds.size.height))
                                                                        * 0.5)
                                                                        - 1.2;
                                                                    if rad <= 1.0 {
                                                                        return;
                                                                    }
                                                                    let segs = 28usize;
                                                                    let mut track =
                                                                        gpui::PathBuilder::stroke(px(1.75));
                                                                    for i in 0..=segs {
                                                                        let a = -std::f32::consts::FRAC_PI_2
                                                                            + (i as f32 / segs as f32)
                                                                                * std::f32::consts::TAU;
                                                                        let pt = point(
                                                                            px(cx + rad * a.cos()),
                                                                            px(cy + rad * a.sin()),
                                                                        );
                                                                        if i == 0 {
                                                                            track.move_to(pt);
                                                                        } else {
                                                                            track.line_to(pt);
                                                                        }
                                                                    }
                                                                    if let Ok(path) = track.build() {
                                                                        window.paint_path(
                                                                            path,
                                                                            rgba(track_rgba),
                                                                        );
                                                                    }
                                                                    let frac = (clamped.max(2) as f32) / 100.0;
                                                                    let arc_segs =
                                                                        ((segs as f32 * frac).ceil() as usize)
                                                                            .max(2);
                                                                    let mut arc =
                                                                        gpui::PathBuilder::stroke(px(1.75));
                                                                    for i in 0..=arc_segs {
                                                                        let a = -std::f32::consts::FRAC_PI_2
                                                                            + (i as f32 / arc_segs as f32)
                                                                                * frac
                                                                                * std::f32::consts::TAU;
                                                                        let pt = point(
                                                                            px(cx + rad * a.cos()),
                                                                            px(cy + rad * a.sin()),
                                                                        );
                                                                        if i == 0 {
                                                                            arc.move_to(pt);
                                                                        } else {
                                                                            arc.line_to(pt);
                                                                        }
                                                                    }
                                                                    if let Ok(path) = arc.build() {
                                                                        window.paint_path(path, rgb(col));
                                                                    }
                                                                },
                                                            )
                                                            .absolute()
                                                            .inset_0(),
                                                        )
                                                        .child(
                                                            div()
                                                                .text_size(px(6.5))
                                                                .font_weight(FontWeight::SEMIBOLD)
                                                                .text_color(rgb(t.text_dim))
                                                                .child(lbl),
                                                        )
                                                };
                                                div()
                                                    .id(SharedString::from(format!("host-metrics-{hid}")))
                                                    .flex_shrink_0()
                                                    .flex()
                                                    .items_center()
                                                    .gap(px(4.0))
                                                    .tooltip(hover_tooltip(tip_head, Some(tip_detail), t))
                                                    .child(make_ring(cpu_pct, cpu_col, "C"))
                                                    .child(make_ring(mem_pct, mem_col, "M"))
                                                    .into_any_element()
                                            }
                                            retty_core::config::HostMetricsStyle::Off => {
                                                div().into_any_element()
                                            }
                                        };
                                        right_row = right_row.child(meter_el);
                                    }

                                    right_row
                                }),
                        )
                        .when_some(animated_sessions, |el, s| el.child(s))
                }))
                .into_any_element(),
        };

        let inner = div()
            .id("sidebar-inner")
            .w(px(SIDEBAR_WIDTH))
            .h_full()
            .flex_shrink_0()
            .flex()
            .flex_col()
            // Top bar matching Rex.app button placement:
            // macOS:         [traffic lights] [sidebar]        [eye] [branch] [⌘]
            // Windows/Linux: [dino] [sidebar]                  [eye] [branch] [⌘]
            .child(
                div()
                    .h(px(TOP_BAR_HEIGHT))
                    .pl(px(if cfg!(target_os = "macos") && !is_fullscreen {
                        78.0
                    } else if cfg!(target_os = "macos") {
                        12.0
                    } else {
                        10.0
                    }))
                    .pr(px(0.0))
                    .flex()
                    .items_center()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .when(!cfg!(target_os = "macos"), |el| {
                                el.child(self.render_dino_menu_button("dino-app-menu-in", cx))
                            })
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
                            ),
                    )
                    // Dedicated non-interactive drag spacer (never wraps buttons so Windows WM_NCHITTEST won't swallow clicks)
                    .child(self.window_drag_spacer(cx))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(2.0))
                            .when(vertical_tabs && !self.config.phone_mode, |el| {
                                el.child(
                                    div()
                                        .id("sidebar-phone-mode-btn")
                                        .w(px(26.0))
                                        .h(px(26.0))
                                        .rounded(px(7.0))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .cursor_pointer()
                                        .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                        .tooltip(hover_tooltip(
                                            lang.pick("Phone Mode", "手机模式"),
                                            None,
                                            t,
                                        ))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.toggle_phone_mode(cx)
                                        }))
                                        .child(icon_phone_mode(t.text_dim)),
                                )
                            })
                            .child(
                                // Eye icon: opens the Waiting / Needs-Attention agents popover across all hosts,
                                // or stays highlighted when pinned to the sidebar (click to unpin back to Sessions).
                                div()
                                    .id("eye-waiting-btn")
                                    .relative()
                                    .w(px(26.0))
                                    .h(px(26.0))
                                    .rounded(px(7.0))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .when(eye_pinned, |el| {
                                        el.bg(rgba(t.accent_soft))
                                            .border_1()
                                            .border_color(pinned_border)
                                    })
                                    .when(!eye_pinned && waiting_open, |el| {
                                        el.bg(rgb(t.sidebar_active))
                                    })
                                    .cursor_pointer()
                                    .hover(move |s| {
                                        if eye_pinned {
                                            s.bg(rgba((t.accent << 8) | if t.dark { 0x42 } else { 0x2E }))
                                        } else {
                                            s.bg(rgb(t.sidebar_hover))
                                        }
                                    })
                                    .tooltip(hover_tooltip(
                                        if eye_pinned {
                                            lang.pick(
                                                "Unpin Activity (back to Sessions)",
                                                "取消固定活动面板（返回会话列表）",
                                            )
                                        } else {
                                            lang.pick("Waiting & Activity", "等待与运行状态")
                                        },
                                        sc_waiting,
                                        t,
                                    ))
                                    .on_click(cx.listener(|this, _, _, cx| this.toggle_waiting_popover(cx)))
                                    .child(icon_eye(if waiting_open || eye_pinned { t.accent } else { t.text_dim }))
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
                                // Git Branch icon: opens overview of all Git projects & worktrees across hosts,
                                // or stays highlighted when pinned to the sidebar (click to unpin back to Sessions).
                                div()
                                    .id("git-repos-btn")
                                    .relative()
                                    .w(px(26.0))
                                    .h(px(26.0))
                                    .rounded(px(7.0))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .when(git_pinned, |el| {
                                        el.bg(rgba(t.accent_soft))
                                            .border_1()
                                            .border_color(pinned_border)
                                    })
                                    .when(!git_pinned && git_popover_open, |el| {
                                        el.bg(rgb(t.sidebar_active))
                                    })
                                    .cursor_pointer()
                                    .hover(move |s| {
                                        if git_pinned {
                                            s.bg(rgba((t.accent << 8) | if t.dark { 0x42 } else { 0x2E }))
                                        } else {
                                            s.bg(rgb(t.sidebar_hover))
                                        }
                                    })
                                    .tooltip(hover_tooltip(
                                        if git_pinned {
                                            lang.pick(
                                                "Unpin Git Projects (back to Sessions)",
                                                "取消固定 Git 面板（返回会话列表）",
                                            )
                                        } else {
                                            lang.pick("Git Projects & Branches", "Git 工程与分支")
                                        },
                                        if git_pinned || has_git_repos {
                                            None
                                        } else {
                                            Some(lang.pick("No Git repos detected yet", "暂未检测到 Git 工程").to_string())
                                        },
                                        t,
                                    ))
                                    .on_click(cx.listener(|this, _, _, cx| this.toggle_git_popover(cx)))
                                    .child(icon_git_branch(
                                        if git_popover_open || git_pinned { t.accent } else { t.text_dim },
                                        14.5,
                                    )),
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
                            ),
                    ),
            )
            // Main sidebar area: Hosts → Sessions list OR pinned Activity / Git panel
            .child(main_sidebar_body)
            // Bottom bar (Rex-style): [Filter area -> fades in/out on hover of filter area only]   [Update?] [Hosts] [Settings]
            .child(
                div()
                    .id("sidebar-footer")
                    .h(px(40.0))
                    .pl(px(10.0))
                    .pr(px(4.0))
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    // Left filter area: Filter icon button is ALWAYS visible; hovering the filter area
                    // smoothly fades the Rex-style pill shell & text input in/out around it with zero icon shift.
                    .child({
                        let pill_bg = if t.dark {
                            rgba((t.pane_bg << 8) | 0xD8)
                        } else {
                            rgba(0x0000000D)
                        };
                        let pill_and_input = div()
                            .id("sidebar-filter-bar")
                            .size_full()
                            .pl(px(29.0))
                            .pr(px(8.0))
                            .rounded(px(999.0))
                            .bg(pill_bg)
                            .border_1()
                            .border_color(if filter_focused || has_filter_query {
                                rgb(t.accent)
                            } else {
                                rgb(t.border_subtle)
                            })
                            .flex()
                            .items_center()
                            .gap(px(4.0))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .child(self.sidebar_filter_input.clone()),
                            )
                            .when(has_filter_query, |row| {
                                row.child(
                                    div()
                                        .id("sidebar-filter-clear")
                                        .flex_shrink_0()
                                        .w(px(16.0))
                                        .h(px(16.0))
                                        .rounded(px(999.0))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .cursor_pointer()
                                        .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                            cx.stop_propagation();
                                        })
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.clear_sidebar_filter(cx);
                                        }))
                                        .child(icon_close(t.text_dim, 9.0)),
                                )
                            });

                        let animated_pill: AnyElement = if filter_anim_gen == 0 {
                            pill_and_input
                                .opacity(if show_filter_bar { 1.0 } else { 0.0 })
                                .into_any_element()
                        } else {
                            let anim_id = SharedString::from(format!(
                                "sidebar-filter-fade-{filter_anim_gen}"
                            ));
                            pill_and_input
                                .with_animation(
                                    anim_id,
                                    Animation::new(Duration::from_millis(180))
                                        .with_easing(ease_out_quint()),
                                    move |el, delta| {
                                        let alpha = if show_filter_bar {
                                            delta
                                        } else {
                                            1.0 - delta
                                        };
                                        el.opacity(alpha)
                                    },
                                )
                                .into_any_element()
                        };

                        div()
                            .id("sidebar-filter-area")
                            .flex_1()
                            .min_w(px(0.0))
                            .h_full()
                            .flex()
                            .items_center()
                            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                                if this.sidebar_filter_hovered != *hovered {
                                    this.sidebar_filter_hovered = *hovered;
                                    cx.notify();
                                }
                            }))
                            .child(
                                div()
                                    .relative()
                                    .w_full()
                                    .h(px(28.0))
                                    .child(animated_pill)
                                    // Always-visible Filter button anchored at exact same x as the pill's leading icon
                                    .child(
                                        div()
                                            .id("footer-filter-btn")
                                            .absolute()
                                            .left(px(2.5))
                                            .top(px(1.0))
                                            .w(px(26.0))
                                            .h(px(26.0))
                                            .rounded(px(999.0))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .cursor_pointer()
                                            .when(!show_filter_bar, |el| {
                                                el.hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                            })
                                            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                                cx.stop_propagation();
                                            })
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.sidebar_filter_hovered = true;
                                                let focus = this
                                                    .sidebar_filter_input
                                                    .read(cx)
                                                    .focus_handle
                                                    .clone();
                                                window.focus(&focus, cx);
                                                cx.notify();
                                            }))
                                            .child(icon_filter(
                                                if filter_focused || has_filter_query {
                                                    t.accent
                                                } else {
                                                    t.text_dim
                                                },
                                                15.0,
                                            )),
                                    ),
                            )
                    })
                    // Right side: optional update badge + Hosts (globe) + Settings (gear at the far right)
                    .child(
                        div()
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .gap(px(2.0))
                            .when_some(
                                match &self.update_status {
                                    UpdateStatus::Available(u) => Some(u.version.clone()),
                                    UpdateStatus::Downloaded(dl) => Some(dl.update.version.clone()),
                                    _ => None,
                                },
                                |slot, ver| {
                                    slot.child(
                                        div()
                                            .id("footer-update-badge")
                                            .mr(px(2.0))
                                            .px(px(6.0))
                                            .py(px(2.0))
                                            .rounded(px(999.0))
                                            .bg(rgba(t.accent_soft))
                                            .border_1()
                                            .border_color(rgb(t.accent))
                                            .text_size(px(10.0))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(rgb(t.accent))
                                            .cursor_pointer()
                                            .hover(move |s| {
                                                s.bg(rgb(t.accent)).text_color(rgb(0xFFFFFF))
                                            })
                                            .tooltip(hover_tooltip(
                                                lang.pick(
                                                    "Update available — click to install",
                                                    "有新版本可用，点击更新",
                                                ),
                                                None,
                                                t,
                                            ))
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.open_settings(SettingsTab::General, window, cx);
                                            }))
                                            .child(format!("↑ v{ver}")),
                                    )
                                },
                            )
                            .child(
                                div()
                                    .id("footer-hosts")
                                    .flex_shrink_0()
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
                            )
                            .child(
                                div()
                                    .id("footer-settings")
                                    .flex_shrink_0()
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
                                        this.open_settings(SettingsTab::General, window, cx);
                                    }))
                                    .child(icon_settings(t.text_dim)),
                            ),
                    ),
            );

        let sidebar_anim_active = match self.sidebar_anim_until {
            Some(until) if std::time::Instant::now() < until => {
                self.sidebar_anim_gen > 0 && window_visible
            }
            Some(_) => {
                self.sidebar_anim_until = None;
                false
            }
            None => false,
        };
        let wrap = div().h_full().overflow_hidden().child(inner);
        if sidebar_anim_active {
            wrap.with_animation(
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
            .into_any_element()
        } else {
            wrap.w(px(if target_open { SIDEBAR_WIDTH } else { 0.0 }))
                .into_any_element()
        }
    }
}
