use super::*;

impl WorkspaceView {
    // ---- Level 3: Modern Floating Rounded Split Pane Cards (matching Rex.app!) ----

    pub(super) fn handle_floating_mouse_move(&mut self, ev: &MouseMoveEvent, cx: &mut Context<Self>) {
        if self.split_drag.is_some() {
            if ev.pressed_button != Some(MouseButton::Left) {
                self.finish_split_drag(cx);
                return;
            }
            if let Some(ref mut drag) = self.split_drag {
                let b = drag.container_bounds;
                let ratio = if drag.is_horizontal {
                    let w = f32::from(b.size.width).max(1.0) as f64;
                    ((f32::from(ev.position.x) - f32::from(b.origin.x)) as f64 / w).clamp(0.12, 0.88)
                } else {
                    let h = f32::from(b.size.height).max(1.0) as f64;
                    ((f32::from(ev.position.y) - f32::from(b.origin.y)) as f64 / h).clamp(0.12, 0.88)
                };
                if (ratio - drag.live_ratio).abs() > 0.002 {
                    drag.live_ratio = ratio;
                    drag.dirty = true;
                    cx.notify();
                }
            }
            return;
        }
        if self.floating_drag.is_none() {
            return;
        }
        if ev.pressed_button != Some(MouseButton::Left) {
            self.finish_floating_drag(cx);
            return;
        }
        let body = self.workspace_body_bounds.get();
        let bw = f32::from(body.size.width).max(1.0) as f64;
        let bh = f32::from(body.size.height).max(1.0) as f64;
        if let Some(ref mut drag) = self.floating_drag {
            let dx = (f32::from(ev.position.x) - f32::from(drag.start_mouse.x)) as f64 / bw;
            let dy = (f32::from(ev.position.y) - f32::from(drag.start_mouse.y)) as f64 / bh;
            let [sx, sy, sw, sh] = drag.start_bounds;
            drag.live_bounds = match drag.mode {
                FloatingDragMode::Move => {
                    let nx = (sx + dx).clamp(0.0, (1.0 - sw).max(0.0));
                    let ny = (sy + dy).clamp(0.0, (1.0 - sh).max(0.0));
                    [nx, ny, sw, sh]
                }
                FloatingDragMode::ResizeE => {
                    let nw = (sw + dx).clamp(0.18, (1.0 - sx).max(0.18));
                    [sx, sy, nw, sh]
                }
                FloatingDragMode::ResizeW => {
                    let right = sx + sw;
                    let nx = (sx + dx).clamp(0.0, (right - 0.18).max(0.0));
                    let nw = (right - nx).clamp(0.18, 1.0);
                    [nx, sy, nw, sh]
                }
                FloatingDragMode::ResizeS => {
                    let nh = (sh + dy).clamp(0.16, (1.0 - sy).max(0.16));
                    [sx, sy, sw, nh]
                }
                FloatingDragMode::ResizeSE => {
                    let nw = (sw + dx).clamp(0.18, (1.0 - sx).max(0.18));
                    let nh = (sh + dy).clamp(0.16, (1.0 - sy).max(0.16));
                    [sx, sy, nw, nh]
                }
                FloatingDragMode::ResizeSW => {
                    let right = sx + sw;
                    let nx = (sx + dx).clamp(0.0, (right - 0.18).max(0.0));
                    let nw = (right - nx).clamp(0.18, 1.0);
                    let nh = (sh + dy).clamp(0.16, (1.0 - sy).max(0.16));
                    [nx, sy, nw, nh]
                }
            };
            if dx.abs() > 0.002 || dy.abs() > 0.002 {
                drag.dirty = true;
            }
            cx.notify();
        }
    }

    pub(super) fn finish_split_drag(&mut self, cx: &mut Context<Self>) {
        if let Some(drag) = self.split_drag.take() {
            if drag.dirty {
                self.backend.send(HostCommand::ResizePane {
                    host_id: drag.host_id.clone(),
                    session_id: drag.session_id.clone(),
                    direction: drag.direction,
                    before_block_id: drag.before_block_id,
                    after_block_id: drag.after_block_id,
                    ratio: drag.live_ratio,
                });
                self.invalidate_window_terminal_sizes(
                    &drag.host_id,
                    &drag.session_id,
                    Some(&drag.window_id),
                    cx,
                );
            }
            cx.notify();
        }
    }

    pub(super) fn finish_floating_drag(&mut self, cx: &mut Context<Self>) {
        self.finish_split_drag(cx);
        if let Some(drag) = self.floating_drag.take() {
            if drag.dirty {
                self.backend.send(HostCommand::ResizeLayer {
                    host_id: drag.host_id.clone(),
                    session_id: drag.session_id.clone(),
                    layer_id: drag.layer_id,
                    bounds: drag.live_bounds,
                });
                self.invalidate_window_terminal_sizes(
                    &drag.host_id,
                    &drag.session_id,
                    Some(&drag.window_id),
                    cx,
                );
            }
            cx.notify();
        }
    }

    pub(super) fn render_pane_tree(
        &mut self,
        host: &HostSnapshot,
        session_id: &str,
        win: &WindowView,
        node: &LayoutNode,
        floating_ctx: Option<(&str, [f64; 4])>,
        pane_count: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if let Some(split) = &node.split {
            let t = self.theme;
            let is_horizontal = split.direction == "horizontal";
            let before_bid = first_leaf_block_id(&split.before);
            let after_bid = first_leaf_block_id(&split.after);
            let split_key = node.split_id.clone().unwrap_or_else(|| {
                format!(
                    "{}:{}:{}",
                    split.direction,
                    before_bid.as_deref().unwrap_or(""),
                    after_bid.as_deref().unwrap_or("")
                )
            });
            let is_dragging_this = self
                .split_drag
                .as_ref()
                .is_some_and(|d| d.split_key == split_key && d.host_id == host.config.id && d.session_id == session_id);
            let live_ratio = self
                .split_drag
                .as_ref()
                .filter(|d| d.split_key == split_key && d.host_id == host.config.id && d.session_id == session_id)
                .map(|d| d.live_ratio)
                .unwrap_or(split.ratio)
                .clamp(0.12, 0.88);
            let ratio = live_ratio as f32;

            let before_el = self.render_pane_tree(host, session_id, win, &split.before, floating_ctx, pane_count, cx);
            let after_el = self.render_pane_tree(host, session_id, win, &split.after, floating_ctx, pane_count, cx);

            let bounds_cell = Rc::new(Cell::new(Bounds::default()));
            let bounds_for_canvas = bounds_cell.clone();
            let hid_s = host.config.id.clone();
            let sid_s = session_id.to_string();
            let wid_s = win.window_id.clone();
            let dir_s = split.direction.clone();
            let split_key_s = split_key.clone();
            let handle_grp = SharedString::from(format!("split-grp-{split_key}"));

            let divider: AnyElement = if let (Some(b_bid), Some(a_bid)) = (before_bid, after_bid) {
                let handle = div()
                    .id(SharedString::from(format!("split-handle-{split_key}")))
                    .group(handle_grp.clone())
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            if ev.click_count >= 2 {
                                // Double-click divider resets split evenly to 50/50
                                this.backend.send(HostCommand::ResizePane {
                                    host_id: hid_s.clone(),
                                    session_id: sid_s.clone(),
                                    direction: dir_s.clone(),
                                    before_block_id: b_bid.clone(),
                                    after_block_id: a_bid.clone(),
                                    ratio: 0.5,
                                });
                                this.invalidate_window_terminal_sizes(&hid_s, &sid_s, Some(&wid_s), cx);
                                cx.notify();
                                return;
                            }
                            let cb = bounds_cell.get();
                            this.split_drag = Some(SplitDragState {
                                host_id: hid_s.clone(),
                                session_id: sid_s.clone(),
                                window_id: wid_s.clone(),
                                split_key: split_key_s.clone(),
                                direction: dir_s.clone(),
                                before_block_id: b_bid.clone(),
                                after_block_id: a_bid.clone(),
                                is_horizontal,
                                container_bounds: cb,
                                live_ratio,
                                dirty: false,
                            });
                            cx.notify();
                        }),
                    );
                if is_horizontal {
                    handle
                        .w(px(8.0))
                        .h_full()
                        .cursor_col_resize()
                        .child(
                            div()
                                .w(px(3.0))
                                .h(px(36.0))
                                .rounded(px(99.0))
                                .bg(rgb(if is_dragging_this { t.accent } else { t.border }))
                                .opacity(if is_dragging_this { 1.0 } else { 0.0 })
                                .group_hover(handle_grp, move |s| s.opacity(0.95).bg(rgb(t.accent))),
                        )
                        .into_any_element()
                } else {
                    handle
                        .h(px(8.0))
                        .w_full()
                        .cursor_row_resize()
                        .child(
                            div()
                                .h(px(3.0))
                                .w(px(36.0))
                                .rounded(px(99.0))
                                .bg(rgb(if is_dragging_this { t.accent } else { t.border }))
                                .opacity(if is_dragging_this { 1.0 } else { 0.0 })
                                .group_hover(handle_grp, move |s| s.opacity(0.95).bg(rgb(t.accent))),
                        )
                        .into_any_element()
                }
            } else if is_horizontal {
                div().w(px(8.0)).h_full().flex_shrink_0().into_any_element()
            } else {
                div().h(px(8.0)).w_full().flex_shrink_0().into_any_element()
            };

            let container = if is_horizontal {
                div().relative().size_full().flex().flex_row()
            } else {
                div().relative().size_full().flex().flex_col()
            };
            return container
                .child(
                    canvas(
                        move |bounds, _, _| {
                            bounds_for_canvas.set(bounds);
                        },
                        |_, _, _, _| {},
                    )
                    .absolute()
                    .inset_0()
                    .size_full(),
                )
                .child(
                    div()
                        .flex_basis(px(0.0))
                        .flex_grow(ratio)
                        .min_w(px(0.0))
                        .min_h(px(0.0))
                        .size_full()
                        .child(before_el),
                )
                .child(divider)
                .child(
                    div()
                        .flex_basis(px(0.0))
                        .flex_grow(1.0 - ratio)
                        .min_w(px(0.0))
                        .min_h(px(0.0))
                        .size_full()
                        .child(after_el),
                )
                .into_any_element();
        }

        if let Some(bid) = &node.block_id {
            return self
                .render_single_pane(host, session_id, win, bid, floating_ctx, pane_count, cx)
                .into_any_element();
        }
        div().size_full().into_any_element()
    }

    pub(super) fn render_single_pane(
        &mut self,
        host: &HostSnapshot,
        session_id: &str,
        win: &WindowView,
        block_id: &str,
        floating_ctx: Option<(&str, [f64; 4])>,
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
        let is_floating = floating_ctx.is_some();
        let floating_layer_id = floating_ctx.map(|(lid, _)| lid.to_string());
        let floating_bounds = floating_ctx.map(|(_, b)| b);
        let anchor_tiled_bid = win.first_tiled_block_id().map(String::from);

        let meta = host.blocks.get(block_id);
        let raw_block_label = win
            .blocks()
            .into_iter()
            .find(|b| b.block_id == block_id)
            .and_then(|b| b.label.clone());
        let block_custom_label = custom_block_label(raw_block_label.as_deref())
            .unwrap_or("")
            .to_string();
        let prog = program_name(meta);
        let title = block_title_with_label(raw_block_label.as_deref(), meta);
        let (pane_primary, subtitle_path) = split_block_title_parts(raw_block_label.as_deref(), meta);

        let peer_owner = host.block_peer_owner_label(&sid, &bid);
        let terminal_entity = self.get_or_create_terminal(&hid, &sid, &bid, cx);
        if terminal_entity.read(cx).peer_owner != peer_owner {
            terminal_entity.update(cx, |tv, _| {
                tv.peer_owner = peer_owner;
            });
        }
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
        let hid_flt_btn = hid.clone();
        let sid_flt_btn = sid.clone();
        let wid_flt_btn = wid.clone();
        let bid_flt_btn = bid.clone();
        let hid_close = hid.clone();
        let sid_close = sid.clone();
        let bid_close = bid.clone();

        let hid_focus = hid.clone();
        let sid_focus = sid.clone();
        let wid_focus = wid.clone();
        let bid_focus = bid.clone();
        let lid_focus = floating_layer_id.clone();

        let hid_drag_move = hid.clone();
        let sid_drag_move = sid.clone();
        let wid_drag_move = wid.clone();
        let bid_drag_move = bid.clone();
        let lid_drag_move = floating_layer_id.clone();

        let hid_drag_res = hid.clone();
        let sid_drag_res = sid.clone();
        let wid_drag_res = wid.clone();
        let bid_drag_res = bid.clone();
        let lid_drag_res = floating_layer_id.clone();

        let hid_pane_ctx = hid.clone();
        let sid_pane_ctx = sid.clone();
        let wid_pane_ctx = wid.clone();
        let bid_pane_ctx = bid.clone();
        let anchor_tiled_ctx = anchor_tiled_bid.clone();
        let pane_drag_sub = self
            .lang()
            .pick("Drop onto a tab, +, or another pane", "拖到标签页、+ 或其他窗格");

        let hid_drop_mv = hid.clone();
        let sid_drop_mv = sid.clone();
        let bid_drop_mv = bid.clone();
        let hid_drop = hid.clone();
        let sid_drop = sid.clone();
        let wid_drop = wid.clone();
        let bid_drop = bid.clone();
        let drop_preview_zone = if cx.has_active_drag() {
            self.pane_drop_preview
                .as_ref()
                .filter(|(target_bid, _)| target_bid == &bid)
                .map(|(_, z)| *z)
        } else {
            None
        };
        let hid_file_drop = hid.clone();
        let sid_file_drop = sid.clone();
        let wid_file_drop = wid.clone();
        let bid_file_drop = bid.clone();
        let term_for_file_drop = terminal_entity.clone();

        let lang = self.lang();
        let sc_split_h = self.shortcut_hint(AppAction::SplitRight);
        let sc_split_v = self.shortcut_hint(AppAction::SplitDown);
        let sc_float = self.shortcut_hint(AppAction::ToggleFloatPane);
        let sc_zoom = self.shortcut_hint(AppAction::ZoomPane);
        let sc_close_pane = self.shortcut_hint(AppAction::ClosePane);
        let pane_group = SharedString::from(format!("pane-grp-{hid}-{bid}"));
        let bkey = (hid.clone(), bid.clone());
        let is_entering_pane = self.entering_blocks.contains(&bkey);
        let is_closing_pane = self.closing_blocks.contains(&bkey);
        let moved_seq = self.moved_blocks.get(&bkey).copied();
        let can_zoom = pane_count > 1 || is_zoomed;
        let can_float = pane_count > 1 || is_floating;

        let pane_git_repo: Option<(crate::git::GitRepoWorktrees, String)> = meta
            .and_then(|m| m.pwd.as_deref())
            .and_then(|p| host.worktree_for_cwd(p))
            .map(|(repo, wt)| (repo.clone(), crate::git::normalize_path_key(&wt.path)));
        let pane_state = meta.and_then(|m| m.top_status()).map(|st| st.state.as_str());
        let pane_is_working = pane_state == Some("working");
        let pane_has_unseen = meta.is_some_and(|m| m.unseen && !is_focused);
        let pane_icon_badge = resolve_icon_status_kind(pane_state, pane_has_unseen);
        let agent_kind_hint = retty_core::agent_chat::detect_pane_agent(meta);
        let has_agent = agent_kind_hint != retty_core::agent_chat::AgentKind::Unknown;
        let chat_on = self.is_agent_chat_active(&hid, &bid);
        let hid_chat_btn = hid.clone();
        let bid_chat_btn = bid.clone();
        let terminal_usage = if has_agent && !chat_on {
            self.poll_terminal_agent_usage(&hid, &bid, agent_kind_hint, pane_is_working, cx)
        } else {
            if !has_agent {
                self.clear_terminal_agent_usage(&hid, &bid);
            }
            None
        };
        let agent_chat_entity = if chat_on {
            Some(self.get_or_create_agent_chat(
                &hid,
                &sid,
                &bid,
                pane_state.map(String::from),
                agent_kind_hint,
                meta.and_then(|m| m.pwd.clone()),
                pane_primary.clone(),
                cx,
            ))
        } else {
            None
        };
        let use_cutout = self.config.pane_icon_cutout;
        let working_effect = self.config.working_icon_effect;
        let working_comet_rgb = program_accent_color(&prog, t.dark, t.working);
        let working_comet_id = SharedString::from(format!(
            "pane-glow-{hid}-{bid}-{:?}",
            working_effect
        ));

        // Each split pane is an opaque, subtly lifted Rex-style card — either with the signature
        // top-left icon cutout contour or a classic rounded rectangle depending on user preference.
        let pane_border: Hsla = if drop_preview_zone.is_some() {
            rgb(t.accent).into()
        } else if is_floating {
            if is_focused {
                rgb(t.accent).into()
            } else {
                rgb(t.border).into()
            }
        } else if t.dark {
            rgba(0xFFFFFF18).into()
        } else {
            rgba(0x00000014).into()
        };
        let pane_fill_rgb = t.pane_bg;
        let pane_dark = t.dark;
        let classic_shadows: Vec<BoxShadow> = if is_floating {
            vec![
                BoxShadow {
                    color: rgba(if t.dark { 0x00000066 } else { 0x00000022 }).into(),
                    offset: point(px(0.0), px(8.0)),
                    blur_radius: px(20.0),
                    spread_radius: px(-2.0),
                    inset: false,
                },
                BoxShadow {
                    color: rgba(if t.dark { 0x00000048 } else { 0x00000014 }).into(),
                    offset: point(px(0.0), px(1.5)),
                    blur_radius: px(4.0),
                    spread_radius: px(0.0),
                    inset: false,
                },
            ]
        } else if cfg!(target_os = "macos") {
            if t.dark {
                vec![
                    BoxShadow {
                        color: rgba(0x00000020).into(),
                        offset: point(px(0.0), px(1.5)),
                        blur_radius: px(4.5),
                        spread_radius: px(-1.0),
                        inset: false,
                    },
                    BoxShadow {
                        color: rgba(0x00000022).into(),
                        offset: point(px(0.0), px(0.5)),
                        blur_radius: px(1.5),
                        spread_radius: px(0.0),
                        inset: false,
                    },
                ]
            } else {
                vec![
                    BoxShadow {
                        color: rgba(0x0000000C).into(),
                        offset: point(px(0.0), px(1.5)),
                        blur_radius: px(5.0),
                        spread_radius: px(-1.0),
                        inset: false,
                    },
                    BoxShadow {
                        color: rgba(0x0000000A).into(),
                        offset: point(px(0.0), px(0.5)),
                        blur_radius: px(1.5),
                        spread_radius: px(0.0),
                        inset: false,
                    },
                ]
            }
        } else if t.dark {
            vec![
                BoxShadow {
                    color: rgba(0x0000001C).into(),
                    offset: point(px(0.0), px(1.0)),
                    blur_radius: px(3.0),
                    spread_radius: px(-1.0),
                    inset: false,
                },
                BoxShadow {
                    color: rgba(0x0000001E).into(),
                    offset: point(px(0.0), px(0.5)),
                    blur_radius: px(1.0),
                    spread_radius: px(0.0),
                    inset: false,
                },
            ]
        } else {
            vec![
                BoxShadow {
                    color: rgba(0x0000000A).into(),
                    offset: point(px(0.0), px(1.0)),
                    blur_radius: px(3.0),
                    spread_radius: px(-1.0),
                    inset: false,
                },
                BoxShadow {
                    color: rgba(0x00000008).into(),
                    offset: point(px(0.0), px(0.5)),
                    blur_radius: px(1.0),
                    spread_radius: px(0.0),
                    inset: false,
                },
            ]
        };
        let pane_anim_visible =
            self.last_window_active && self.window_visible && !self.has_modal_covering_workspace();
        let effect_duration_ms = match working_effect {
            WorkingIconEffect::Comet => 1450,
            WorkingIconEffect::Breathe => 1900,
            WorkingIconEffect::Off => 1450,
        };
        let working_progress = if pane_anim_visible && pane_is_working {
            self.anim_phase(effect_duration_ms)
        } else {
            0.35
        };
        let _ = working_comet_id;
        let cutout_working_el = if use_cutout && pane_is_working {
            render_working_icon_effect(
                working_effect,
                working_comet_rgb,
                pane_dark,
                PANE_CORNER_ICON_INSET - 3.0,
                PANE_CORNER_ICON_INSET - 3.0,
                PANE_CORNER_ICON_SIZE + 6.0,
                pane_anim_visible,
                working_progress,
            )
        } else {
            None
        };
        let inline_working_el = if !use_cutout && pane_is_working {
            render_working_icon_effect(
                working_effect,
                working_comet_rgb,
                pane_dark,
                -3.0,
                -3.0,
                26.0,
                pane_anim_visible,
                working_progress,
            )
        } else {
            None
        };
        let card = div()
            .id(SharedString::from(format!("pane-{hid}-{bid}")))
            .group(pane_group.clone())
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .when(use_cutout, |el| {
                el.child(
                    canvas(
                        |_, _, _| {},
                        move |rect, _, window, _| {
                            paint_notched_pane_surface(
                                rect,
                                pane_fill_rgb,
                                pane_border,
                                pane_dark,
                                is_floating,
                                window,
                            );
                        },
                    )
                    .absolute()
                    .inset_0()
                    .size_full(),
                )
                .when_some(cutout_working_el, |el, glow| el.child(glow))
                .child(
                    div()
                        .absolute()
                        .left(px(PANE_CORNER_ICON_INSET))
                        .top(px(PANE_CORNER_ICON_INSET))
                        .child(pane_corner_badge(
                            &prog,
                            PANE_CORNER_ICON_SIZE,
                            &t,
                            pane_icon_badge,
                        )),
                )
            })
            .when(!use_cutout, |el| {
                el.rounded(px(PANE_CORNER_RADIUS))
                    .bg(rgb(t.pane_bg))
                    .border_1()
                    .border_color(pane_border)
                    .shadow(classic_shadows)
                    .overflow_hidden()
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    if let Some(ref lid) = lid_focus {
                        this.backend.send(HostCommand::RaiseLayer {
                            host_id: hid_focus.clone(),
                            session_id: sid_focus.clone(),
                            layer_id: lid.clone(),
                        });
                    }
                    this.focus_pane(
                        hid_focus.clone(),
                        sid_focus.clone(),
                        wid_focus.clone(),
                        bid_focus.clone(),
                        cx,
                    );
                }),
            )
            .on_drag_move::<DragPane>(cx.listener(move |this, ev: &DragMoveEvent<DragPane>, _, cx| {
                let drag = ev.drag(cx);
                let valid = drag.host_id == hid_drop_mv
                    && drag.session_id == sid_drop_mv
                    && drag.block_id != bid_drop_mv;
                if !valid {
                    return;
                }
                if ev.bounds.contains(&ev.event.position) {
                    let zone = compute_pane_drop_zone(ev.event.position, ev.bounds);
                    let next = Some((bid_drop_mv.clone(), zone));
                    if this.pane_drop_preview != next {
                        this.pane_drop_preview = next;
                        cx.notify();
                    }
                } else if this
                    .pane_drop_preview
                    .as_ref()
                    .is_some_and(|(b, _)| b == &bid_drop_mv)
                {
                    this.pane_drop_preview = None;
                    cx.notify();
                }
            }))
            .drag_over::<gpui::ExternalPaths>(move |style, _, _, _| {
                style
                    .rounded(px(PANE_CORNER_RADIUS))
                    .border_2()
                    .border_color(rgb(t.accent))
            })
            .on_drop(cx.listener(move |this, paths: &gpui::ExternalPaths, window, cx| {
                if paths.0.is_empty() {
                    return;
                }
                this.focus_pane(
                    hid_file_drop.clone(),
                    sid_file_drop.clone(),
                    wid_file_drop.clone(),
                    bid_file_drop.clone(),
                    cx,
                );
                let files = paths.0.to_vec();
                let in_chat = this.is_agent_chat_active(&hid_file_drop, &bid_file_drop);
                if in_chat {
                    if let Some(chat) = this
                        .agent_chats
                        .get(&(hid_file_drop.clone(), bid_file_drop.clone()))
                        .cloned()
                    {
                        chat.update(cx, |cv, cx| {
                            cv.stage_local_paths(files, cx);
                        });
                    }
                } else {
                    term_for_file_drop.update(cx, |tv, cx| {
                        window.focus(&tv.focus_handle, cx);
                        tv.attach_external_paths(files, cx);
                    });
                }
            }))
            .on_drop(cx.listener(move |this, drag: &DragPane, _, cx| {
                let preview = this.pane_drop_preview.take();
                if drag.host_id != hid_drop || drag.session_id != sid_drop || drag.block_id == bid_drop {
                    cx.notify();
                    return;
                }
                let zone = preview
                    .filter(|(b, _)| b == &bid_drop)
                    .map(|(_, z)| z)
                    .unwrap_or(PaneDropZone::Center);
                this.mark_block_moved(hid_drop.clone(), drag.block_id.clone(), cx);
                match zone {
                    PaneDropZone::Left => {
                        this.backend.send(HostCommand::MoveBlock {
                            host_id: hid_drop.clone(),
                            session_id: sid_drop.clone(),
                            block_id: drag.block_id.clone(),
                            anchor_block_id: bid_drop.clone(),
                            direction: "horizontal".into(),
                            side: "before".into(),
                        });
                    }
                    PaneDropZone::Right => {
                        this.backend.send(HostCommand::MoveBlock {
                            host_id: hid_drop.clone(),
                            session_id: sid_drop.clone(),
                            block_id: drag.block_id.clone(),
                            anchor_block_id: bid_drop.clone(),
                            direction: "horizontal".into(),
                            side: "after".into(),
                        });
                    }
                    PaneDropZone::Top => {
                        this.backend.send(HostCommand::MoveBlock {
                            host_id: hid_drop.clone(),
                            session_id: sid_drop.clone(),
                            block_id: drag.block_id.clone(),
                            anchor_block_id: bid_drop.clone(),
                            direction: "vertical".into(),
                            side: "before".into(),
                        });
                    }
                    PaneDropZone::Bottom => {
                        this.backend.send(HostCommand::MoveBlock {
                            host_id: hid_drop.clone(),
                            session_id: sid_drop.clone(),
                            block_id: drag.block_id.clone(),
                            anchor_block_id: bid_drop.clone(),
                            direction: "vertical".into(),
                            side: "after".into(),
                        });
                    }
                    PaneDropZone::Center => {
                        if drag.source_window_id == wid_drop {
                            this.mark_block_moved(hid_drop.clone(), bid_drop.clone(), cx);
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
                    }
                }
                this.focus_pane(hid_drop.clone(), sid_drop.clone(), wid_drop.clone(), drag.block_id.clone(), cx);
            }))
            // Pane titlebar: notched mode aligns midline to the floating 22×22 corner icon;
            // classic mode renders the 20×20 icon (with badge & working glow) inline inside the header.
            .child(
                div()
                    .id(SharedString::from(format!("pane-hdr-{bid}")))
                    .h(px(if use_cutout { PANE_HEADER_HEIGHT } else { 34.0 }))
                    .when(use_cutout, |el| {
                        el.mb(px((PANE_NOTCH_SIZE - PANE_HEADER_HEIGHT).max(0.0)))
                    })
                    .w_full()
                    .pl(px(if use_cutout { PANE_NOTCH_SIZE + 10.0 } else { 11.0 }))
                    .pr(px(10.0))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .cursor_grab()
                    .when(!is_floating, |el| {
                        el.on_drag(drag_pane, move |drag, _, _, cx| {
                            cx.new(|_| DragGhostView {
                                title: drag.title.clone().into(),
                                subtitle: pane_drag_sub.into(),
                                program: Some(drag.program.clone()),
                                theme: t,
                            })
                        })
                    })
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            this.open_context_menu(
                                ev.position,
                                ContextMenuKind::Pane {
                                    host_id: hid_pane_ctx.clone(),
                                    session_id: sid_pane_ctx.clone(),
                                    window_id: wid_pane_ctx.clone(),
                                    block_id: bid_pane_ctx.clone(),
                                    current_label: block_custom_label.clone(),
                                    is_floating,
                                    can_float,
                                    anchor_tiled_block_id: anchor_tiled_ctx.clone(),
                                },
                                cx,
                            );
                        }),
                    )
                    .when(is_floating, |el| {
                        let start_b = floating_bounds.unwrap_or([0.15, 0.12, 0.68, 0.72]);
                        el.on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                                cx.stop_propagation();
                                if let Some(ref lid) = lid_drag_move {
                                    this.backend.send(HostCommand::RaiseLayer {
                                        host_id: hid_drag_move.clone(),
                                        session_id: sid_drag_move.clone(),
                                        layer_id: lid.clone(),
                                    });
                                    this.floating_drag = Some(FloatingDragState {
                                        host_id: hid_drag_move.clone(),
                                        session_id: sid_drag_move.clone(),
                                        window_id: wid_drag_move.clone(),
                                        layer_id: lid.clone(),
                                        mode: FloatingDragMode::Move,
                                        start_mouse: ev.position,
                                        start_bounds: start_b,
                                        live_bounds: start_b,
                                        dirty: false,
                                    });
                                }
                                this.focus_pane(
                                    hid_drag_move.clone(),
                                    sid_drag_move.clone(),
                                    wid_drag_move.clone(),
                                    bid_drag_move.clone(),
                                    cx,
                                );
                            }),
                        )
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .flex()
                            .items_center()
                            .gap(px(7.5))
                            .when(!use_cutout, |el| {
                                el.child(
                                    div()
                                        .relative()
                                        .w(px(20.0))
                                        .h(px(20.0))
                                        .flex_shrink_0()
                                        .when_some(inline_working_el, |wrap, glow| wrap.child(glow))
                                        .child(pane_corner_badge(&prog, 20.0, &t, pane_icon_badge)),
                                )
                            })
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .overflow_hidden()
                                    .flex()
                                    .items_center()
                                    .gap(px(5.5))
                                    .child(
                                        div()
                                            .when(subtitle_path.is_some(), |el| el.flex_shrink_0())
                                            .when(subtitle_path.is_none(), |el| el.min_w(px(0.0)).truncate())
                                            .text_size(px(12.5))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(if is_focused { t.text } else { t.text_dim }))
                                            .child(pane_primary),
                                    )
                                    .when_some(subtitle_path, |el, p| {
                                        let copy_path = meta
                                            .and_then(|m| m.pwd.as_deref())
                                            .and_then(crate::state::host::normalize_pwd_path)
                                            .unwrap_or_else(|| p.clone());
                                        let is_copied = self
                                            .copied_pane_path
                                            .as_ref()
                                            .is_some_and(|(h, b)| h == &hid && b == &bid);
                                        let hid_cp = hid.clone();
                                        let bid_cp = bid.clone();
                                        let copy_path_click = copy_path.clone();
                                        let label = if is_copied {
                                            format!("{p} ✓")
                                        } else {
                                            p
                                        };
                                        el.child(
                                            div()
                                                .flex_1()
                                                .min_w(px(0.0))
                                                .flex()
                                                .items_center()
                                                .child(
                                                    div()
                                                        .id(SharedString::from(format!("pane-path-{bid}")))
                                                        .min_w(px(0.0))
                                                        .px(px(3.5))
                                                        .py(px(0.5))
                                                        .rounded(px(4.0))
                                                        .overflow_hidden()
                                                        .text_size(px(12.5))
                                                        .font_weight(FontWeight::NORMAL)
                                                        .text_color(rgb(if is_copied { t.accent } else { t.text_dim }))
                                                        .opacity(if is_copied { 1.0 } else { 0.78 })
                                                        .truncate()
                                                        .cursor_pointer()
                                                        .hover(move |s| {
                                                            s.bg(rgb(t.sidebar_hover))
                                                                .text_color(rgb(t.text))
                                                                .opacity(1.0)
                                                        })
                                                        .tooltip(hover_tooltip(
                                                            if is_copied {
                                                                lang.pick("Copied path", "已复制路径")
                                                            } else {
                                                                lang.pick("Click to copy path", "点击复制路径")
                                                            },
                                                            Some(copy_path),
                                                            t,
                                                        ))
                                                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                                            cx.stop_propagation();
                                                        })
                                                        .on_click(cx.listener(move |this, _, _, cx| {
                                                            this.copy_pane_path(
                                                                &hid_cp,
                                                                &bid_cp,
                                                                copy_path_click.clone(),
                                                                cx,
                                                            );
                                                        }))
                                                        .child(label),
                                                ),
                                        )
                                    }),
                            ),
                    )
                    // Right-aligned lightweight current worktree badge (branch + count); hover expands full list
                    .when_some(pane_git_repo, |el, (repo, active_wt_norm)| {
                        let Some(active_wt) = repo
                            .worktrees
                            .iter()
                            .find(|wt| crate::git::normalize_path_key(&wt.path) == active_wt_norm)
                            .or_else(|| repo.worktrees.first())
                        else {
                            return el;
                        };
                        let wt_count = repo.worktrees.len();
                        let tab_count = host
                            .session_tabs_in_worktree(session_id, &active_wt.path)
                            .len();
                        let is_hover_open = self
                            .hovered_pane_wt_menu
                            .as_ref()
                            .is_some_and(|st| st.host_id == host.config.id && st.block_id == bid);
                        let badge_fg = if is_hover_open { t.accent } else { t.text_dim };
                        let badge_bg: Hsla = if is_hover_open {
                            rgba((t.accent << 8) | if t.dark { 0x26 } else { 0x1A }).into()
                        } else if t.dark {
                            rgba(0xFFFFFF0C).into()
                        } else {
                            rgba(0x00000008).into()
                        };

                        let strip_bounds_cell = Rc::new(Cell::new(Bounds::default()));
                        let strip_bounds_canvas = strip_bounds_cell.clone();
                        let strip_bounds_hover = strip_bounds_cell;
                        let hid_h = host.config.id.clone();
                        let sid_h = session_id.to_string();
                        let bid_h = bid.clone();
                        let root_h = repo.repo_root.clone();
                        let active_h = active_wt_norm;

                        let hid_ctx = host.config.id.clone();
                        let sid_ctx = session_id.to_string();
                        let root_ctx = repo.repo_root.clone();
                        let name_ctx = repo.repo_name.clone();
                        let path_ctx = active_wt.path.clone();
                        let dir_ctx = active_wt.dir_name.clone();
                        let branch_ctx = active_wt.branch.clone();
                        let is_main = active_wt.is_main;

                        el.child(
                            div()
                                .id(SharedString::from(format!("pane-git-strip-{bid}")))
                                .relative()
                                .flex_shrink_0()
                                .max_w(px(164.0))
                                .px(px(6.0))
                                .py(px(1.5))
                                .rounded(px(5.0))
                                .bg(badge_bg)
                                .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                .cursor_pointer()
                                .flex()
                                .items_center()
                                .gap(px(4.0))
                                .text_size(px(10.5))
                                .text_color(rgb(badge_fg))
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .on_mouse_down(
                                    MouseButton::Right,
                                    cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                                        cx.stop_propagation();
                                        this.open_context_menu(
                                            ev.position,
                                            ContextMenuKind::Worktree {
                                                host_id: hid_ctx.clone(),
                                                session_id: sid_ctx.clone(),
                                                repo_root: root_ctx.clone(),
                                                repo_name: name_ctx.clone(),
                                                worktree_path: path_ctx.clone(),
                                                dir_name: dir_ctx.clone(),
                                                branch: branch_ctx.clone(),
                                                is_main,
                                                tab_count,
                                            },
                                            cx,
                                        );
                                    }),
                                )
                                .on_hover(cx.listener(move |this, hovered: &bool, window, cx| {
                                    let b = strip_bounds_hover.get();
                                    let anchor = if f32::from(b.size.width) > 0.0 {
                                        point(b.right(), b.bottom())
                                    } else {
                                        let mp = window.mouse_position();
                                        point(mp.x, mp.y + px(12.0))
                                    };
                                    this.hover_pane_wt_trigger(
                                        hid_h.clone(),
                                        sid_h.clone(),
                                        bid_h.clone(),
                                        root_h.clone(),
                                        active_h.clone(),
                                        anchor,
                                        *hovered,
                                        cx,
                                    );
                                }))
                                .child(
                                    canvas(
                                        move |bounds, _, _| {
                                            strip_bounds_canvas.set(bounds);
                                        },
                                        |_, _, _, _| {},
                                    )
                                    .absolute()
                                    .inset_0()
                                    .size_full(),
                                )
                                .child(icon_git_branch(badge_fg, 10.5))
                                .child(
                                    div()
                                        .min_w(px(0.0))
                                        .truncate()
                                        .font_weight(FontWeight::MEDIUM)
                                        .child(active_wt.branch.clone()),
                                )
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .px(px(3.5))
                                        .rounded(px(3.5))
                                        .bg(rgba(if t.dark { 0xFFFFFF14 } else { 0x00000010 }))
                                        .text_size(px(9.5))
                                        .text_color(rgb(badge_fg))
                                        .child(format!("{wt_count}")),
                                ),
                        )
                    })
                    // Compact terminal-mode agent usage pill in the pane titlebar (only when an agent
                    // is running in this pane and currently in Terminal mode — Chat mode shows its
                    // own usage bar in the bottom footer).
                    .when_some(terminal_usage, |el, usage| {
                        let short_model = usage
                            .model
                            .as_deref()
                            .map(agent_chat::format_short_model_name);
                        let mono_font: SharedString = self.config.font_family.clone().into();
                        let hid_u = hid.clone();
                        let sid_u = sid.clone();
                        let wid_u = wid.clone();
                        let bid_u = bid.clone();
                        let is_probing_usage =
                            self.terminal_usage_probing.contains(&(hid.clone(), bid.clone()));
                        let pill_bg: Hsla = if is_probing_usage {
                            rgba((t.accent << 8) | if t.dark { 0x24 } else { 0x18 }).into()
                        } else if t.dark {
                            rgba(0xFFFFFF0C).into()
                        } else {
                            rgba(0x00000008).into()
                        };

                        let mut tip_parts: Vec<String> = Vec::new();
                        if let Some(ref plan) = usage.plan_label {
                            tip_parts.push(plan.clone());
                        }
                        if let Some(ref m) = short_model {
                            tip_parts.push(m.clone());
                        }
                        if let Some(ctx_pct) = usage.context_percent {
                            if usage.context_tokens > 0 {
                                tip_parts.push(format!(
                                    "ctx {ctx_pct}% ({})",
                                    retty_core::agent_chat::format_compact_tokens(
                                        usage.context_tokens
                                    )
                                ));
                            } else {
                                tip_parts.push(format!("ctx {ctx_pct}%"));
                            }
                        } else if usage.context_tokens > 0 {
                            tip_parts.push(format!(
                                "{} tok",
                                retty_core::agent_chat::format_compact_tokens(usage.context_tokens)
                            ));
                        }
                        for qw in usage.quota_windows.iter().take(2) {
                            if let Some(ref rh) = qw.reset_hint {
                                tip_parts.push(format!("{} {}% ({rh})", qw.label, qw.used_percent));
                            } else {
                                tip_parts.push(format!("{} {}%", qw.label, qw.used_percent));
                            }
                        }
                        if let Some(ref cost) = usage.cost_label {
                            if cost != "$0.00" {
                                tip_parts.push(cost.clone());
                            }
                        }
                        let tip_title = if tip_parts.is_empty() {
                            lang.pick("Agent Usage", "Agent 用量").to_string()
                        } else {
                            tip_parts.join(" · ")
                        };
                        let usage_cmd = match agent_kind_hint {
                            retty_core::agent_chat::AgentKind::Codex => "/status",
                            retty_core::agent_chat::AgentKind::Omp
                            | retty_core::agent_chat::AgentKind::Pi => "/session",
                            retty_core::agent_chat::AgentKind::OpenCode => "/sessions",
                            _ => "/usage",
                        };
                        let tip_sub = if matches!(lang, Lang::Zh) {
                            format!("点击执行 {usage_cmd} 刷新用量与配额")
                        } else {
                            format!("Click to run {usage_cmd} & refresh quota")
                        };

                        let mut meter_rows: Vec<(String, u8, Option<String>)> = Vec::new();
                        if let Some(ctx_pct) = usage.context_percent {
                            let tok_hint = (usage.context_tokens > 0).then(|| {
                                retty_core::agent_chat::format_compact_tokens(usage.context_tokens)
                            });
                            meter_rows.push(("ctx".to_string(), ctx_pct, tok_hint));
                        }
                        for qw in usage.quota_windows.iter().take(2) {
                            let rh = qw
                                .reset_hint
                                .as_deref()
                                .map(retty_core::agent_chat::format_compact_reset_hint)
                                .filter(|s| !s.is_empty());
                            meter_rows.push((qw.label.clone(), qw.used_percent, rh));
                        }

                        let has_any_hint = meter_rows.iter().any(|(_, _, h)| h.is_some());
                        let row_count = meter_rows.len();
                        let (row_h, bar_w, bar_h, font_sz, row_gap) = match row_count {
                            3 => (8.5_f32, 26.0_f32, 3.0_f32, 8.0_f32, 0.5_f32),
                            2 => (10.0_f32, 28.0_f32, 3.5_f32, 8.5_f32, 1.5_f32),
                            _ => (18.0_f32, 28.0_f32, 4.0_f32, 9.5_f32, 0.0_f32),
                        };

                        let render_meter_row = |label: String, pct: u8, hint: Option<String>| {
                            let clamped = pct.min(100) as f32;
                            let fill_w = (bar_w * (clamped / 100.0))
                                .max(if pct > 0 { 2.0 } else { 0.0 });
                            let fill_col = if pct >= 90 {
                                t.error
                            } else if pct >= 70 {
                                t.blocked
                            } else {
                                t.online
                            };
                            let pct_col = if pct >= 85 { t.blocked } else { t.text_dim };
                            div()
                                .h(px(row_h))
                                .flex()
                                .items_center()
                                .gap(px(3.5))
                                .child(
                                    div()
                                        .w(px(if row_count >= 2 { 15.0 } else { 18.0 }))
                                        .font_family(mono_font.clone())
                                        .text_size(px(font_sz))
                                        .line_height(px(row_h))
                                        .text_color(rgb(t.text_faint))
                                        .child(label),
                                )
                                .child(
                                    div()
                                        .w(px(bar_w))
                                        .h(px(bar_h))
                                        .rounded_full()
                                        .bg(rgba(if t.dark { 0xFFFFFF18 } else { 0x00000014 }))
                                        .overflow_hidden()
                                        .child(
                                            div()
                                                .h_full()
                                                .w(px(fill_w))
                                                .rounded_full()
                                                .bg(rgb(fill_col)),
                                        ),
                                )
                                .child(
                                    div()
                                        .w(px(if row_count >= 2 { 20.0 } else { 24.0 }))
                                        .flex()
                                        .justify_end()
                                        .font_family(mono_font.clone())
                                        .text_size(px(font_sz))
                                        .line_height(px(row_h))
                                        .text_color(rgb(pct_col))
                                        .child(format!("{pct}%")),
                                )
                                .when(has_any_hint, |row| {
                                    row.child(
                                        div()
                                            .min_w(px(if row_count >= 2 { 30.0 } else { 36.0 }))
                                            .flex()
                                            .justify_end()
                                            .font_family(mono_font.clone())
                                            .text_size(px((font_sz - 0.5).max(7.0)))
                                            .line_height(px(row_h))
                                            .text_color(rgb(t.text_faint))
                                            .child(hint.unwrap_or_default()),
                                    )
                                })
                        };

                        el.child(
                            div()
                                .id(SharedString::from(format!("pane-term-usage-{bid}")))
                                .flex_shrink_0()
                                .px(px(6.0))
                                .py(px(if row_count >= 3 { 1.0 } else { 2.0 }))
                                .rounded(px(5.5))
                                .bg(pill_bg)
                                .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                .cursor_pointer()
                                .flex()
                                .flex_col()
                                .justify_center()
                                .gap(px(row_gap))
                                .tooltip(hover_tooltip(tip_title, Some(tip_sub), t))
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.refresh_terminal_usage(
                                        hid_u.clone(),
                                        sid_u.clone(),
                                        wid_u.clone(),
                                        bid_u.clone(),
                                        agent_kind_hint,
                                        cx,
                                    );
                                }))
                                .when(!meter_rows.is_empty(), |pill| {
                                    pill.children(
                                        meter_rows
                                            .into_iter()
                                            .map(|(lbl, pct, hint)| {
                                                render_meter_row(lbl, pct, hint)
                                            }),
                                    )
                                })
                                .when(row_count == 0, |pill| {
                                    let fallback_txt = if usage.context_tokens > 0 {
                                        format!(
                                            "{} tok",
                                            retty_core::agent_chat::format_compact_tokens(
                                                usage.context_tokens
                                            )
                                        )
                                    } else {
                                        short_model
                                            .clone()
                                            .unwrap_or_else(|| "usage".to_string())
                                    };
                                    pill.h(px(21.0)).child(
                                        div()
                                            .font_family(mono_font.clone())
                                            .text_size(px(9.5))
                                            .text_color(rgb(t.text_dim))
                                            .child(fallback_txt),
                                    )
                                }),
                        )
                    })
                    // Agent Chat / Terminal toggle button: shown ONLY when a supported agent is running
                    // in this pane or when the pane is already in Chat mode.
                    .when(has_agent || chat_on, |el| {
                        let toggle_bg: Hsla = if chat_on {
                            rgba((t.accent << 8) | if t.dark { 0x30 } else { 0x20 }).into()
                        } else if t.dark {
                            rgba(0xFFFFFF0E).into()
                        } else {
                            rgba(0x0000000A).into()
                        };
                        el.child(
                            div()
                                .id(SharedString::from(format!("pane-chat-toggle-{bid}")))
                                .flex_shrink_0()
                                .w(px(22.0))
                                .h(px(21.0))
                                .rounded(px(5.5))
                                .bg(toggle_bg)
                                .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                .cursor_pointer()
                                .flex()
                                .items_center()
                                .justify_center()
                                .tooltip(hover_tooltip(
                                    if chat_on {
                                        lang.pick("Switch to Terminal", "切换为终端")
                                    } else {
                                        lang.pick("Switch to Agent Chat", "切换为对话视图")
                                    },
                                    None,
                                    t,
                                ))
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.toggle_agent_chat(&hid_chat_btn, &bid_chat_btn, window, cx);
                                }))
                                .child(if chat_on {
                                    icon_terminal(t.accent, 12.5).into_any_element()
                                } else {
                                    icon_chat(t.accent, 12.5).into_any_element()
                                }),
                        )
                    })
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
                                    let shell = this.default_shell_for_host(&hid_split_h);
                                    this.pending_focus_new_block =
                                        Some((hid_split_h.clone(), sid_split_h.clone()));
                                    this.backend.send(HostCommand::SplitBlock {
                                        host_id: hid_split_h.clone(),
                                        session_id: sid_split_h.clone(),
                                        anchor_block_id: bid_split_h.clone(),
                                        direction: "horizontal".into(),
                                        shell,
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
                                    let shell = this.default_shell_for_host(&hid_split_v);
                                    this.pending_focus_new_block =
                                        Some((hid_split_v.clone(), sid_split_v.clone()));
                                    this.backend.send(HostCommand::SplitBlock {
                                        host_id: hid_split_v.clone(),
                                        session_id: sid_split_v.clone(),
                                        anchor_block_id: bid_split_v.clone(),
                                        direction: "vertical".into(),
                                        shell,
                                    });
                                }),
                            ))
                            .child(pane_icon_btn(
                                format!("float-{bid}"),
                                icon_float(
                                    is_floating,
                                    if !can_float {
                                        t.text_faint
                                    } else if is_floating {
                                        t.accent
                                    } else {
                                        t.text_dim
                                    },
                                ),
                                if !can_float {
                                    lang.pick("Float (split into multiple panes first)", "悬浮（需先分屏）")
                                } else if is_floating {
                                    lang.pick("Dock to Tiled Layout", "停靠到平铺布局")
                                } else {
                                    lang.pick("Float Pane", "悬浮窗格")
                                },
                                if can_float { sc_float } else { None },
                                t,
                                can_float,
                                cx.listener(move |this, _, _, cx| {
                                    if is_floating {
                                        this.backend.send(HostCommand::UnfloatBlock {
                                            host_id: hid_flt_btn.clone(),
                                            session_id: sid_flt_btn.clone(),
                                            block_id: bid_flt_btn.clone(),
                                            anchor_tiled_block_id: anchor_tiled_bid.clone(),
                                        });
                                    } else {
                                        this.backend.send(HostCommand::FloatBlock {
                                            host_id: hid_flt_btn.clone(),
                                            session_id: sid_flt_btn.clone(),
                                            window_id: Some(wid_flt_btn.clone()),
                                            block_id: bid_flt_btn.clone(),
                                        });
                                    }
                                    cx.notify();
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
                                    this.trigger_zoom_anim();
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
            // Live libghostty-vt GPU terminal canvas or native Agent Chat UI
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h(px(0.0))
                    .w_full()
                    .pb(px(if cfg!(target_os = "macos") { 3.0 } else { 2.0 }))
                    .rounded_b(px(PANE_CORNER_RADIUS))
                    .overflow_hidden()
                    .flex()
                    .flex_col()
                    .child(if let Some(chat_el) = agent_chat_entity {
                        div()
                            .relative()
                            .flex_1()
                            .min_h(px(0.0))
                            .w_full()
                            .overflow_hidden()
                            .child(
                                div()
                                    .absolute()
                                    .inset_0()
                                    .size_full()
                                    .px(px(1.0))
                                    .child(chat_el),
                            )
                            .into_any_element()
                    } else {
                        terminal_entity.into_any_element()
                    })
                    .when_some(
                        self.terminal_search
                            .as_ref()
                            .filter(|s| s.host_id == host.config.id && s.block_id == bid)
                            .map(|s| (s.input.clone(), s.query.clone())),
                        |el, (search_input, search_query)| {
                            let (match_total, match_sel) = self
                                .backend
                                .terminal_state(&host.config.id, &bid)
                                .map(|st| {
                                    let f = st.snapshot_frame();
                                    (f.search_total, f.search_selected)
                                })
                                .unwrap_or((0, None));
                            let has_query = !search_query.is_empty();
                            let count_label = if !has_query {
                                String::new()
                            } else if match_total == 0 {
                                "0/0".to_string()
                            } else {
                                let cur = match_sel.map(|i| i + 1).unwrap_or(1);
                                format!("{cur}/{match_total}")
                            };
                            let count_color = if has_query && match_total == 0 {
                                t.error
                            } else {
                                t.text_dim
                            };
                            let bar_bg = if t.dark {
                                rgba((t.sidebar_bg << 8) | 0xF2)
                            } else {
                                rgba((t.pane_bg << 8) | 0xF5)
                            };
                            el.child(
                                div()
                                    .id(SharedString::from(format!("term-search-bar-{bid}")))
                                    .absolute()
                                    .top(px(8.0))
                                    .right(px(12.0))
                                    .w(px(316.0))
                                    .px(px(8.0))
                                    .py(px(5.0))
                                    .rounded(px(9.0))
                                    .bg(bar_bg)
                                    .border_1()
                                    .border_color(rgb(t.border))
                                    .shadow(vec![BoxShadow {
                                        color: gpui::hsla(0.0, 0.0, 0.0, if t.dark { 0.38 } else { 0.14 }),
                                        offset: point(px(0.0), px(4.0)),
                                        blur_radius: px(12.0),
                                        spread_radius: px(0.0),
                                        inset: false,
                                    }])
                                    .flex()
                                    .items_center()
                                    .gap(px(5.0))
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                    .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w(px(0.0))
                                            .child(search_input),
                                    )
                                    .when(!count_label.is_empty(), |row| {
                                        row.child(
                                            div()
                                                .px(px(4.0))
                                                .text_size(px(11.0))
                                                .text_color(rgb(count_color))
                                                .child(count_label),
                                        )
                                    })
                                    .child(
                                        div()
                                            .id("term-search-prev")
                                            .w(px(22.0))
                                            .h(px(22.0))
                                            .rounded(px(5.0))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .cursor_pointer()
                                            .text_size(px(12.0))
                                            .text_color(rgb(if match_total > 0 { t.text } else { t.text_faint }))
                                            .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.step_terminal_search(false, cx);
                                            }))
                                            .child("↑"),
                                    )
                                    .child(
                                        div()
                                            .id("term-search-next")
                                            .w(px(22.0))
                                            .h(px(22.0))
                                            .rounded(px(5.0))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .cursor_pointer()
                                            .text_size(px(12.0))
                                            .text_color(rgb(if match_total > 0 { t.text } else { t.text_faint }))
                                            .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.step_terminal_search(true, cx);
                                            }))
                                            .child("↓"),
                                    )
                                    .child(
                                        div()
                                            .id("term-search-close")
                                            .w(px(22.0))
                                            .h(px(22.0))
                                            .rounded(px(5.0))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .cursor_pointer()
                                            .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.close_terminal_search(cx);
                                            }))
                                            .child(icon_close(t.text_dim, 12.0)),
                                    ),
                            )
                        },
                    ),
            )
            // 5-zone pane drop preview overlay (Left / Right / Top / Bottom split, or Center swap)
            .when_some(drop_preview_zone, |el, zone| {
                let (zone_label, box_el) = match zone {
                    PaneDropZone::Left => (
                        lang.pick("Split Left", "左侧分屏"),
                        div().absolute().left(px(6.0)).top(px(6.0)).bottom(px(6.0)).w(relative(0.48)),
                    ),
                    PaneDropZone::Right => (
                        lang.pick("Split Right", "右侧分屏"),
                        div().absolute().right(px(6.0)).top(px(6.0)).bottom(px(6.0)).w(relative(0.48)),
                    ),
                    PaneDropZone::Top => (
                        lang.pick("Split Top", "上方分屏"),
                        div().absolute().left(px(6.0)).right(px(6.0)).top(px(6.0)).h(relative(0.48)),
                    ),
                    PaneDropZone::Bottom => (
                        lang.pick("Split Bottom", "下方分屏"),
                        div().absolute().left(px(6.0)).right(px(6.0)).bottom(px(6.0)).h(relative(0.48)),
                    ),
                    PaneDropZone::Center => (
                        lang.pick("Swap Panes", "交换窗格"),
                        div().absolute().inset(px(8.0)),
                    ),
                };
                el.child(
                    box_el
                        .rounded(px(9.0))
                        .bg(rgba((t.accent << 8) | 0x26))
                        .border_2()
                        .border_color(rgb(t.accent))
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(
                            div()
                                .px(px(10.0))
                                .py(px(4.0))
                                .rounded(px(999.0))
                                .bg(rgb(t.accent))
                                .text_size(px(11.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(0xFFFFFF))
                                .child(zone_label),
                        ),
                )
            })
            // Interactive edge & corner resize handles when floating (Right, Left, Bottom, SW, SE)
            .when(is_floating, |el| {
                let start_b = floating_bounds.unwrap_or([0.15, 0.12, 0.68, 0.72]);
                let make_res_handler = |mode: FloatingDragMode| {
                    let hid_r = hid_drag_res.clone();
                    let sid_r = sid_drag_res.clone();
                    let wid_r = wid_drag_res.clone();
                    let bid_r = bid_drag_res.clone();
                    let lid_r = lid_drag_res.clone();
                    cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                        cx.stop_propagation();
                        if let Some(ref lid) = lid_r {
                            this.backend.send(HostCommand::RaiseLayer {
                                host_id: hid_r.clone(),
                                session_id: sid_r.clone(),
                                layer_id: lid.clone(),
                            });
                            this.floating_drag = Some(FloatingDragState {
                                host_id: hid_r.clone(),
                                session_id: sid_r.clone(),
                                window_id: wid_r.clone(),
                                layer_id: lid.clone(),
                                mode,
                                start_mouse: ev.position,
                                start_bounds: start_b,
                                live_bounds: start_b,
                                dirty: false,
                            });
                        }
                        this.focus_pane(hid_r.clone(), sid_r.clone(), wid_r.clone(), bid_r.clone(), cx);
                    })
                };
                el.child(
                    // Right edge resize strip
                    div()
                        .id(SharedString::from(format!("float-resize-e-{bid}")))
                        .absolute()
                        .right_0()
                        .top(px(36.0))
                        .bottom(px(16.0))
                        .w(px(6.0))
                        .cursor_ew_resize()
                        .on_mouse_down(MouseButton::Left, make_res_handler(FloatingDragMode::ResizeE)),
                )
                .child(
                    // Left edge resize strip
                    div()
                        .id(SharedString::from(format!("float-resize-w-{bid}")))
                        .absolute()
                        .left_0()
                        .top(px(36.0))
                        .bottom(px(16.0))
                        .w(px(6.0))
                        .cursor_ew_resize()
                        .on_mouse_down(MouseButton::Left, make_res_handler(FloatingDragMode::ResizeW)),
                )
                .child(
                    // Bottom edge resize strip
                    div()
                        .id(SharedString::from(format!("float-resize-s-{bid}")))
                        .absolute()
                        .bottom_0()
                        .left(px(16.0))
                        .right(px(16.0))
                        .h(px(6.0))
                        .cursor_ns_resize()
                        .on_mouse_down(MouseButton::Left, make_res_handler(FloatingDragMode::ResizeS)),
                )
                .child(
                    // Bottom-left corner resize handle
                    div()
                        .id(SharedString::from(format!("float-resize-sw-{bid}")))
                        .absolute()
                        .left_0()
                        .bottom_0()
                        .w(px(16.0))
                        .h(px(16.0))
                        .cursor_nesw_resize()
                        .on_mouse_down(MouseButton::Left, make_res_handler(FloatingDragMode::ResizeSW)),
                )
                .child(
                    // Bottom-right corner resize grip
                    div()
                        .id(SharedString::from(format!("float-resize-{bid}")))
                        .absolute()
                        .right(px(1.0))
                        .bottom(px(1.0))
                        .w(px(16.0))
                        .h(px(16.0))
                        .cursor_nwse_resize()
                        .flex()
                        .items_end()
                        .justify_end()
                        .pr(px(3.0))
                        .pb(px(3.0))
                        .on_mouse_down(MouseButton::Left, make_res_handler(FloatingDragMode::ResizeSE))
                        .child(
                            div()
                                .w(px(7.0))
                                .h(px(7.0))
                                .border_r_2()
                                .border_b_2()
                                .rounded_br(px(2.0))
                                .border_color(rgb(t.text_faint)),
                        ),
                )
            });

        if is_closing_pane {
            div()
                .size_full()
                .child(card)
                .with_animation(
                    SharedString::from(format!("pane-out-{hid}-{bid}")),
                    Animation::new(Duration::from_millis(130)).with_easing(ease_out_quint()),
                    |el, d| el.p(px(10.0 * d)).opacity(1.0 - d),
                )
                .into_any_element()
        } else if is_entering_pane {
            div()
                .size_full()
                .child(card)
                .with_animation(
                    SharedString::from(format!("pane-in-{hid}-{bid}")),
                    Animation::new(Duration::from_millis(200)).with_easing(ease_out_quint()),
                    |el, d| el.p(px(10.0 * (1.0 - d))).opacity(0.25 + 0.75 * d),
                )
                .into_any_element()
        } else if let Some(seq) = moved_seq {
            div()
                .size_full()
                .child(card)
                .with_animation(
                    SharedString::from(format!("pane-move-{hid}-{bid}-{seq}")),
                    Animation::new(Duration::from_millis(210)).with_easing(ease_out_quint()),
                    |el, d| el.p(px(8.0 * (1.0 - d))).opacity(0.6 + 0.4 * d),
                )
                .into_any_element()
        } else {
            card.into_any_element()
        }
    }
}

pub(super) fn pane_icon_btn(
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

pub(super) fn collect_layout_leaf_rects(
    node: &LayoutNode,
    bounds: [f64; 4],
    terminal_ids: &HashSet<&str>,
    seen: &mut HashSet<String>,
    out: &mut Vec<(String, [f64; 4])>,
) {
    if let Some(split) = &node.split {
        let ratio = split.ratio.clamp(0.05, 0.95);
        let [x, y, w, h] = bounds;
        let (before_bounds, after_bounds) = if split.direction == "horizontal" {
            let bw = w * ratio;
            ([x, y, bw, h], [x + bw, y, w - bw, h])
        } else {
            let bh = h * ratio;
            ([x, y, w, bh], [x, y + bh, w, h - bh])
        };
        collect_layout_leaf_rects(&split.before, before_bounds, terminal_ids, seen, out);
        collect_layout_leaf_rects(&split.after, after_bounds, terminal_ids, seen, out);
    } else if let Some(bid) = &node.block_id {
        if terminal_ids.contains(bid.as_str()) && seen.insert(bid.clone()) {
            out.push((bid.clone(), bounds));
        }
    }
}

/// Collect every visible terminal pane in `win` alongside its normalized `[x, y, w, h]` rectangle
/// in visual traversal order (tiled split leaves first, then floating panes).
pub(super) fn collect_window_pane_rects(win: &WindowView) -> Vec<(String, [f64; 4])> {
    let terminal_blocks = win.terminal_blocks();
    let terminal_ids: HashSet<&str> = terminal_blocks
        .iter()
        .map(|b| b.block_id.as_str())
        .collect();
    let mut seen: HashSet<String> = HashSet::new();
    let mut out: Vec<(String, [f64; 4])> = Vec::with_capacity(terminal_blocks.len());

    if let Some(layout) = win.tiled_layout() {
        collect_layout_leaf_rects(layout, [0.0, 0.0, 1.0, 1.0], &terminal_ids, &mut seen, &mut out);
    }
    for layer in win.floating_layers() {
        let bounds = layer.normalized_bounds();
        if let Some(ref layout) = layer.layout {
            collect_layout_leaf_rects(layout, bounds, &terminal_ids, &mut seen, &mut out);
        } else {
            for b in &layer.blocks {
                if b.is_terminal() && seen.insert(b.block_id.clone()) {
                    out.push((b.block_id.clone(), bounds));
                }
            }
        }
    }
    for b in terminal_blocks {
        if seen.insert(b.block_id.clone()) {
            out.push((b.block_id.clone(), [0.0, 0.0, 1.0, 1.0]));
        }
    }
    out
}

/// Cycle to the next (`forward = true`) or previous (`forward = false`) terminal pane in `win`.
pub(super) fn cycle_window_pane(
    win: &WindowView,
    current_block_id: Option<&str>,
    forward: bool,
) -> Option<String> {
    let panes = collect_window_pane_rects(win);
    if panes.len() <= 1 {
        return None;
    }
    let cur = current_block_id
        .and_then(|bid| panes.iter().position(|(id, _)| id == bid))
        .unwrap_or(0);
    let next = if forward {
        (cur + 1) % panes.len()
    } else {
        (cur + panes.len() - 1) % panes.len()
    };
    Some(panes[next].0.clone())
}

/// Find the closest neighbor pane in `dir` relative to `current_block_id` using computed split
/// geometry (works identically for both Rex and `herdr-core` tiled and floating panes).
pub(super) fn find_pane_in_direction(
    win: &WindowView,
    current_block_id: &str,
    dir: PaneFocusDirection,
) -> Option<String> {
    let panes = collect_window_pane_rects(win);
    if panes.len() <= 1 {
        return None;
    }
    let (_, cur) = panes.iter().find(|(id, _)| id == current_block_id)?;
    let (cl, ct, cr, cb) = (cur[0], cur[1], cur[0] + cur[2], cur[1] + cur[3]);
    let (cmx, cmy) = (cur[0] + cur[2] * 0.5, cur[1] + cur[3] * 0.5);

    let mut best_aligned: Option<(f64, f64, &str)> = None;
    let mut best_fallback: Option<(f64, &str)> = None;

    for (bid, rect) in &panes {
        if bid == current_block_id {
            continue;
        }
        let (l, t, r, b) = (rect[0], rect[1], rect[0] + rect[2], rect[1] + rect[3]);
        let (mx, my) = (rect[0] + rect[2] * 0.5, rect[1] + rect[3] * 0.5);
        let dx = mx - cmx;
        let dy = my - cmy;

        let (primary_delta, perp_delta, edge_gap, perp_overlap) = match dir {
            PaneFocusDirection::Left => (
                -dx,
                dy.abs(),
                cl - r,
                cb.min(b) - ct.max(t),
            ),
            PaneFocusDirection::Right => (
                dx,
                dy.abs(),
                l - cr,
                cb.min(b) - ct.max(t),
            ),
            PaneFocusDirection::Up => (
                -dy,
                dx.abs(),
                ct - b,
                cr.min(r) - cl.max(l),
            ),
            PaneFocusDirection::Down => (
                dy,
                dx.abs(),
                t - cb,
                cr.min(r) - cl.max(l),
            ),
        };

        // Tier 0: strictly on the requested side with perpendicular band overlap (adjacent split neighbors)
        if edge_gap >= -1e-3 && perp_overlap > 1e-3 {
            let gap = edge_gap.max(0.0);
            let better = match best_aligned {
                None => true,
                Some((bg, bp, _)) => gap + 1e-4 < bg || ((gap - bg).abs() <= 1e-4 && perp_delta < bp),
            };
            if better {
                best_aligned = Some((gap, perp_delta, bid.as_str()));
            }
        } else if primary_delta > 1e-4 && primary_delta >= perp_delta * 0.5 {
            // Tier 1: fallback for floating or non-overlapping diagonal panes in the directional cone
            let dist = (dx * dx + dy * dy).sqrt();
            if best_fallback.is_none_or(|(bd, _)| dist < bd) {
                best_fallback = Some((dist, bid.as_str()));
            }
        }
    }

    best_aligned
        .map(|(_, _, id)| id.to_string())
        .or_else(|| best_fallback.map(|(_, id)| id.to_string()))
}
