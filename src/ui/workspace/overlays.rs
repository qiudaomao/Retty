use super::*;

impl WorkspaceView {
    // ---- Top-Left ⌘ Action Menu (Multi-Shortcut Editing + Conflict Confirmation) ----

    pub(super) fn render_action_menu(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.theme;
        let lang = self.lang();
        let items = self.filtered_actions();
        let selected_idx = self.action_selected_idx.min(items.len().saturating_sub(1));
        let recording = self.recording_shortcut;
        let conflict = self.shortcut_conflict.clone();
        let q_low = self.action_query.trim().to_ascii_lowercase();
        let active_shell_target: Option<(String, String, Vec<ShellProfile>)> =
            if let (Some(hid), Some(sid)) = (
                self.selected_host_id.clone(),
                self.selected_session_id.clone(),
            ) {
                self.snapshots
                    .iter()
                    .find(|h| h.config.id == hid)
                    .map(|h| {
                        let matched: Vec<ShellProfile> = h
                            .shell_catalog
                            .profiles
                            .iter()
                            .filter(|p| {
                                if q_low.is_empty() {
                                    true
                                } else {
                                    let hay = format!(
                                        "new tab shell {} {} {}",
                                        p.label.to_ascii_lowercase(),
                                        p.id.to_ascii_lowercase(),
                                        p.short_tag()
                                    );
                                    q_low.split_whitespace().all(|tok| hay.contains(tok))
                                }
                            })
                            .cloned()
                            .collect();
                        (hid, sid, matched)
                    })
                    .filter(|(_, _, list)| !list.is_empty())
            } else {
                None
            };
        let shell_action_rows: Vec<AnyElement> =
            if let Some((hid_sh, sid_sh, profiles)) = active_shell_target {
                let mut rows: Vec<AnyElement> = Vec::with_capacity(profiles.len() + 1);
                rows.push(
                    div()
                        .px(px(10.0))
                        .pt(px(8.0))
                        .pb(px(3.0))
                        .text_size(px(10.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(t.text_faint))
                        .child(lang.pick("SHELLS ON THIS HOST", "当前主机可用 Shell"))
                        .into_any_element(),
                );
                for (sidx, prof) in profiles.into_iter().enumerate() {
                    let hid_p = hid_sh.clone();
                    let sid_p = sid_sh.clone();
                    let tag = prof.short_tag();
                    let lbl = prof.label.clone();
                    rows.push(
                        div()
                            .id(SharedString::from(format!("act-shell-{sidx}")))
                            .px(px(10.0))
                            .py(px(7.0))
                            .rounded(px(9.0))
                            .cursor_pointer()
                            .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(8.0))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.action_menu_open = false;
                                this.pending_focus_new_window = Some((hid_p.clone(), sid_p.clone()));
                                this.backend.send(HostCommand::NewWindow {
                                    host_id: hid_p.clone(),
                                    session_id: sid_p.clone(),
                                    anchor_block_id: this.focused_block_id.clone(),
                                    shell: Some(prof.clone()),
                                });
                                cx.notify();
                            }))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(8.0))
                                    .child(
                                        div()
                                            .w(px(30.0))
                                            .h(px(18.0))
                                            .rounded(px(4.0))
                                            .bg(rgb(t.sidebar_active))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .text_size(px(9.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(rgb(t.accent))
                                            .child(tag),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(12.5))
                                            .text_color(rgb(t.text))
                                            .child(if lang == Lang::Zh {
                                                format!("新建标签页 · {lbl}")
                                            } else {
                                                format!("New Tab · {lbl}")
                                            }),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(px(10.5))
                                    .text_color(rgb(t.text_faint))
                                    .child("Shell"),
                            )
                            .into_any_element(),
                    );
                }
                rows
            } else {
                Vec::new()
            };
        let has_shell_rows = !shell_action_rows.is_empty();

        div()
            .id("action-menu-backdrop")
            .occlude()
            .absolute()
            .inset_0()
            .bg(rgba(0x00000055))
            .flex()
            .items_start()
            .justify_center()
            .pt(px(64.0))
            .on_scroll(|_, _, cx| cx.stop_propagation())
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
                    // Search header (supports bilingual English + current language & shortcut queries like "cmd t" / "alt t")
                    .child(
                        div()
                            .h(px(46.0))
                            .px(px(14.0))
                            .border_b_1()
                            .border_color(rgb(t.border_subtle))
                            .flex()
                            .items_center()
                            .gap(px(9.0))
                            .child(icon_search(t.text_dim, 14.0))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .overflow_hidden()
                                    .text_size(px(13.0))
                                    .text_color(rgb(if self.action_query.is_empty() { t.text_faint } else { t.text }))
                                    .truncate()
                                    .child(if self.action_query.is_empty() {
                                        lang.pick(
                                            "Search actions or shortcuts (e.g. new tab, cmd t, alt t)…",
                                            "搜索操作或快捷键（支持中英文，如 new tab、cmd t、alt t）…",
                                        )
                                        .to_string()
                                    } else {
                                        format!("{}▎", self.action_query)
                                    }),
                            )
                            .when(!self.action_query.is_empty(), |el| {
                                el.child(
                                    div()
                                        .id("action-query-clear")
                                        .w(px(20.0))
                                        .h(px(20.0))
                                        .rounded(px(999.0))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .cursor_pointer()
                                        .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.action_query.clear();
                                            this.action_selected_idx = 0;
                                            cx.notify();
                                        }))
                                        .child(icon_close(t.text_dim, 11.0)),
                                )
                            }),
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
                            .when(items.is_empty() && !has_shell_rows, |el| {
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
                            }))
                            .children(shell_action_rows),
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

    pub(super) fn render_server_install_guide_modal(
        &self,
        guide: ServerInstallGuideState,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let t = self.theme;
        let lang = self.lang();
        let is_herdr = guide.backend == HostBackend::HerdrCore;
        let server_name = if is_herdr { "herdr-core" } else { "Rex Server" };
        let guide_url = if is_herdr {
            retty_core::state::host::HERDR_CORE_INSTALL_GUIDE_URL
        } else {
            retty_core::state::host::REX_INSTALL_GUIDE_URL
        };
        let unix_cmd = if is_herdr {
            retty_core::state::host::HERDR_CORE_UNIX_INSTALL_CMD
        } else {
            retty_core::state::host::REX_UNIX_INSTALL_CMD
        };
        let win_cmd = if is_herdr {
            retty_core::state::host::HERDR_CORE_WINDOWS_INSTALL_CMD
        } else {
            retty_core::state::host::REX_WINDOWS_INSTALL_CMD
        };
        let cmd_bg = if t.dark { 0x16181D } else { 0xF1F3F6 };
        let copied_unix = guide.copied_key == Some("unix");
        let copied_win = guide.copied_key == Some("win");
        let copied_log = guide.copied_key == Some("log");
        let can_ssh_install = guide.host_url.starts_with("ssh://");
        let install_snap = guide
            .install_task_id
            .and_then(|tid| self.backend.server_install_task(tid));
        let install_running = install_snap.as_ref().is_some_and(|s| s.running);
        let install_succeeded = install_snap.as_ref().and_then(|s| s.succeeded);
        let host_online = self
            .snapshots
            .iter()
            .any(|h| h.config.id == guide.host_id && h.status == ConnStatus::Online);
        let hid_recon = guide.host_id.clone();
        let hid_install = guide.host_id.clone();
        let hid_retry = guide.host_id.clone();
        let cancel_task_id = guide.install_task_id;

        let title = if is_herdr {
            lang.pick("herdr-core Is Not Installed", "目标主机未安装 herdr-core")
        } else {
            lang.pick("Rex Server Is Not Installed", "目标主机未安装 Rex Server")
        };
        let subtitle = if lang.pick("en", "zh") == "zh" {
            format!(
                "已通过 SSH 连接至 {}，但未在该主机上找到 {}。你可以直接通过 SSH 一键安装，或参考官网指南手动安装后重新连接。",
                guide.host_label, server_name
            )
        } else {
            format!(
                "SSH connected to {}, but {} was not found on this host. Install it directly over SSH below, or follow the official guide and reconnect.",
                guide.host_label, server_name
            )
        };

        div()
            .id("server-install-guide-backdrop")
            .absolute()
            .inset_0()
            .bg(rgba(if t.dark { 0x0000007A } else { 0x0000003E }))
            .flex()
            .items_center()
            .justify_center()
            .occlude()
            .on_scroll(|_, _, cx| cx.stop_propagation())
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    if !install_running {
                        this.close_server_install_guide(false, cx);
                    }
                }),
            )
            .child(
                div()
                    .id("server-install-guide-card")
                    .w(px(if install_snap.is_some() { 580.0 } else { 520.0 }))
                    .max_w(px(620.0))
                    .p(px(22.0))
                    .rounded(px(14.0))
                    .bg(rgb(t.pane_bg))
                    .border_1()
                    .border_color(rgb(t.border))
                    .shadow_lg()
                    .flex()
                    .flex_col()
                    .gap(px(14.0))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    // Header
                    .child(
                        div()
                            .flex()
                            .items_start()
                            .justify_between()
                            .gap(px(10.0))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(10.0))
                                    .child(if is_herdr {
                                        div()
                                            .w(px(30.0))
                                            .h(px(30.0))
                                            .rounded(px(8.0))
                                            .bg(rgba((t.accent << 8) | 0x24))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .text_size(px(12.0))
                                            .font_weight(FontWeight::BOLD)
                                            .text_color(rgb(t.accent))
                                            .child("hc")
                                            .into_any_element()
                                    } else {
                                        program_badge("rex", &t).into_any_element()
                                    })
                                    .child(
                                        div()
                                            .flex()
                                            .flex_col()
                                            .gap(px(2.0))
                                            .child(
                                                div()
                                                    .text_size(px(15.5))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(rgb(t.text))
                                                    .child(title),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(11.5))
                                                    .text_color(rgb(t.text_dim))
                                                    .child(guide.host_url.clone()),
                                            ),
                                    ),
                            )
                            .child(
                                div()
                                    .id("server-install-guide-close-x")
                                    .w(px(24.0))
                                    .h(px(24.0))
                                    .rounded(px(6.0))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.close_server_install_guide(true, cx);
                                    }))
                                    .child(icon_close(t.text_dim, 13.0)),
                            ),
                    )
                    // Subtitle
                    .child(
                        div()
                            .text_size(px(12.5))
                            .line_height(px(18.0))
                            .text_color(rgb(t.text_dim))
                            .child(subtitle),
                    )
                    .when_some(guide.install_start_error.clone(), |el, err| {
                        el.child(
                            div()
                                .w_full()
                                .px(px(10.0))
                                .py(px(7.0))
                                .rounded(px(7.0))
                                .bg(rgba((t.error << 8) | 0x1E))
                                .text_size(px(11.5))
                                .text_color(rgb(t.error))
                                .child(err),
                        )
                    })
                    // Live streaming terminal log panel when SSH install has been started
                    .when_some(install_snap.clone(), |el, snap| {
                        let (status_color, status_text) = if snap.running {
                            (
                                t.blocked,
                                lang.pick("Installing over SSH…", "正在通过 SSH 安装…").to_string(),
                            )
                        } else if snap.succeeded == Some(true) {
                            if host_online {
                                (
                                    t.online,
                                    lang.pick("Installed & Connected ✓", "安装成功并已连接 ✓")
                                        .to_string(),
                                )
                            } else {
                                (
                                    t.online,
                                    lang.pick("Installed · Reconnecting…", "安装完成 · 正在重连…")
                                        .to_string(),
                                )
                            }
                        } else if let Some(code) = snap.exit_code {
                            (
                                t.error,
                                if lang.pick("en", "zh") == "zh" {
                                    format!("安装失败（退出码 {code}）")
                                } else {
                                    format!("Install failed (exit {code})")
                                },
                            )
                        } else {
                            (
                                t.error,
                                lang.pick("Install stopped", "安装已中止").to_string(),
                            )
                        };
                        let log_for_copy = snap.log.clone();
                        let log_lines: Vec<String> = snap
                            .log
                            .lines()
                            .map(|l| l.to_string())
                            .collect();
                        el.child(
                            div()
                                .w_full()
                                .rounded(px(9.0))
                                .bg(rgb(0x0F1116))
                                .border_1()
                                .border_color(rgb(if t.dark { 0x2B303B } else { 0x222630 }))
                                .overflow_hidden()
                                .flex()
                                .flex_col()
                                // Terminal log header bar
                                .child(
                                    div()
                                        .w_full()
                                        .px(px(10.0))
                                        .py(px(6.0))
                                        .bg(rgb(0x171A21))
                                        .border_b_1()
                                        .border_color(rgb(0x252A34))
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
                                                        .w(px(7.5))
                                                        .h(px(7.5))
                                                        .rounded(px(999.0))
                                                        .bg(rgb(status_color)),
                                                )
                                                .child(
                                                    div()
                                                        .text_size(px(11.0))
                                                        .font_weight(FontWeight::MEDIUM)
                                                        .text_color(rgb(status_color))
                                                        .child(status_text),
                                                ),
                                        )
                                        .child(
                                            div()
                                                .id("server-install-guide-copy-log")
                                                .px(px(7.0))
                                                .py(px(2.0))
                                                .rounded(px(5.0))
                                                .bg(rgb(0x252A34))
                                                .text_size(px(10.5))
                                                .text_color(rgb(if copied_log {
                                                    t.online
                                                } else {
                                                    0xC8CDD6
                                                }))
                                                .cursor_pointer()
                                                .hover(|s| s.bg(rgb(0x313744)))
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    this.copy_server_install_guide_cmd(
                                                        "log",
                                                        &log_for_copy,
                                                        cx,
                                                    );
                                                }))
                                                .child(if copied_log {
                                                    lang.pick("Copied ✓", "已复制 ✓")
                                                } else {
                                                    lang.pick("Copy Log", "复制日志")
                                                }),
                                        ),
                                )
                                // Scrollable monospace terminal output
                                .child(
                                    div()
                                        .id("server-install-guide-log-scroll")
                                        .w_full()
                                        .h(px(240.0))
                                        .overflow_y_scroll()
                                        .p(px(10.0))
                                        .flex()
                                        .flex_col()
                                        .gap(px(1.5))
                                        .font_family(self.config.font_family.clone())
                                        .text_size(px(11.0))
                                        .line_height(px(15.5))
                                        .text_color(rgb(0xD7DCE4))
                                        .children(log_lines.into_iter().map(|line| {
                                            let col = if line.starts_with("[Retty]") {
                                                0x7DCFFF
                                            } else if line.starts_with("$ ") {
                                                0x9ECE6A
                                            } else {
                                                0xD7DCE4
                                            };
                                            div()
                                                .w_full()
                                                .min_w(px(0.0))
                                                .text_color(rgb(col))
                                                .child(if line.is_empty() {
                                                    " ".to_string()
                                                } else {
                                                    line
                                                })
                                        })),
                                ),
                        )
                    })
                    // Manual copyable command cards (shown before SSH install starts)
                    .when(install_snap.is_none(), |el| {
                        el.child(
                            div()
                                .w_full()
                                .p(px(10.0))
                                .rounded(px(8.0))
                                .bg(rgb(cmd_bg))
                                .border_1()
                                .border_color(rgb(t.border_subtle))
                                .flex()
                                .flex_col()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .child(
                                            div()
                                                .text_size(px(11.0))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(rgb(t.text_dim))
                                                .child("Linux / macOS"),
                                        )
                                        .child(
                                            div()
                                                .id("server-install-guide-copy-unix")
                                                .px(px(8.0))
                                                .py(px(2.5))
                                                .rounded(px(5.0))
                                                .bg(rgb(t.sidebar_hover))
                                                .text_size(px(10.5))
                                                .text_color(rgb(if copied_unix {
                                                    t.online
                                                } else {
                                                    t.text
                                                }))
                                                .cursor_pointer()
                                                .hover(move |s| s.bg(rgb(t.sidebar_active)))
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    this.copy_server_install_guide_cmd(
                                                        "unix", unix_cmd, cx,
                                                    );
                                                }))
                                                .child(if copied_unix {
                                                    lang.pick("Copied ✓", "已复制 ✓")
                                                } else {
                                                    lang.pick("Copy", "复制")
                                                }),
                                        ),
                                )
                                .child(
                                    div()
                                        .text_size(px(11.0))
                                        .line_height(px(16.0))
                                        .font_family(self.config.font_family.clone())
                                        .text_color(rgb(t.text))
                                        .child(unix_cmd),
                                ),
                        )
                        .child(
                            div()
                                .w_full()
                                .p(px(10.0))
                                .rounded(px(8.0))
                                .bg(rgb(cmd_bg))
                                .border_1()
                                .border_color(rgb(t.border_subtle))
                                .flex()
                                .flex_col()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .child(
                                            div()
                                                .text_size(px(11.0))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(rgb(t.text_dim))
                                                .child("Windows (PowerShell)"),
                                        )
                                        .child(
                                            div()
                                                .id("server-install-guide-copy-win")
                                                .px(px(8.0))
                                                .py(px(2.5))
                                                .rounded(px(5.0))
                                                .bg(rgb(t.sidebar_hover))
                                                .text_size(px(10.5))
                                                .text_color(rgb(if copied_win {
                                                    t.online
                                                } else {
                                                    t.text
                                                }))
                                                .cursor_pointer()
                                                .hover(move |s| s.bg(rgb(t.sidebar_active)))
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    this.copy_server_install_guide_cmd(
                                                        "win", win_cmd, cx,
                                                    );
                                                }))
                                                .child(if copied_win {
                                                    lang.pick("Copied ✓", "已复制 ✓")
                                                } else {
                                                    lang.pick("Copy", "复制")
                                                }),
                                        ),
                                )
                                .child(
                                    div()
                                        .text_size(px(11.0))
                                        .line_height(px(16.0))
                                        .font_family(self.config.font_family.clone())
                                        .text_color(rgb(t.text))
                                        .child(win_cmd),
                                ),
                        )
                    })
                    // Footer actions
                    .child(
                        div()
                            .mt(px(4.0))
                            .w_full()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(8.0))
                                    // Primary CTA: Run over SSH (when ssh:// and not running / not succeeded)
                                    .when(
                                        can_ssh_install
                                            && !install_running
                                            && install_succeeded != Some(true),
                                        |row| {
                                            let hid_click = if install_snap.is_some() {
                                                hid_retry.clone()
                                            } else {
                                                hid_install.clone()
                                            };
                                            row.child(
                                                div()
                                                    .id("server-install-guide-run-ssh")
                                                    .px(px(13.0))
                                                    .py(px(7.5))
                                                    .rounded(px(8.0))
                                                    .bg(rgb(t.accent))
                                                    .text_size(px(12.5))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(rgb(0xFFFFFF))
                                                    .cursor_pointer()
                                                    .hover(|s| s.opacity(0.9))
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        this.start_server_install_over_ssh(
                                                            hid_click.clone(),
                                                            cx,
                                                        );
                                                    }))
                                                    .child(if install_snap.is_some() {
                                                        lang.pick("Retry over SSH", "重试 SSH 安装")
                                                    } else {
                                                        lang.pick(
                                                            "Install over SSH",
                                                            "通过 SSH 一键安装",
                                                        )
                                                    }),
                                            )
                                        },
                                    )
                                    .when(install_running, |row| {
                                        row.child(
                                            div()
                                                .id("server-install-guide-cancel-ssh")
                                                .px(px(12.0))
                                                .py(px(7.5))
                                                .rounded(px(8.0))
                                                .bg(rgba((t.error << 8) | 0x22))
                                                .border_1()
                                                .border_color(rgba((t.error << 8) | 0x66))
                                                .text_size(px(12.5))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(rgb(t.error))
                                                .cursor_pointer()
                                                .hover(move |s| s.bg(rgba((t.error << 8) | 0x34)))
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    if let Some(tid) = cancel_task_id {
                                                        this.backend.cancel_ssh_server_install(tid);
                                                        cx.notify();
                                                    }
                                                }))
                                                .child(lang.pick("Cancel Install", "取消安装")),
                                        )
                                    })
                                    // Official Install Guide link button
                                    .child(
                                        div()
                                            .id("server-install-guide-open-url")
                                            .px(px(12.0))
                                            .py(px(7.5))
                                            .rounded(px(8.0))
                                            .bg(rgb(if can_ssh_install {
                                                t.sidebar_hover
                                            } else {
                                                t.accent
                                            }))
                                            .when(can_ssh_install, |btn| {
                                                btn.border_1().border_color(rgb(t.border_subtle))
                                            })
                                            .text_size(px(12.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(rgb(if can_ssh_install {
                                                t.text
                                            } else {
                                                0xFFFFFF
                                            }))
                                            .cursor_pointer()
                                            .hover(move |s| {
                                                if can_ssh_install {
                                                    s.bg(rgb(t.sidebar_active))
                                                } else {
                                                    s.opacity(0.9)
                                                }
                                            })
                                            .on_click(move |_, _, cx| {
                                                cx.open_url(guide_url);
                                            })
                                            .child(lang.pick(
                                                "Official Guide ↗",
                                                "官网指南 ↗",
                                            )),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(8.0))
                                    .when(!install_running && !host_online, |row| {
                                        row.child(
                                            div()
                                                .id("server-install-guide-reconnect")
                                                .px(px(12.0))
                                                .py(px(7.5))
                                                .rounded(px(8.0))
                                                .bg(rgb(t.sidebar_hover))
                                                .border_1()
                                                .border_color(rgb(t.border_subtle))
                                                .text_size(px(12.5))
                                                .text_color(rgb(t.text))
                                                .cursor_pointer()
                                                .hover(move |s| s.bg(rgb(t.sidebar_active)))
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    this.close_server_install_guide(false, cx);
                                                    this.backend.send(HostCommand::Reconnect {
                                                        host_id: hid_recon.clone(),
                                                    });
                                                }))
                                                .child(lang.pick("Reconnect", "重新连接")),
                                        )
                                    })
                                    .child(
                                        div()
                                            .id("server-install-guide-close")
                                            .px(px(12.0))
                                            .py(px(7.5))
                                            .rounded(px(8.0))
                                            .bg(if host_online && install_succeeded == Some(true) {
                                                rgb(t.accent)
                                            } else {
                                                rgba(0x00000000)
                                            })
                                            .text_size(px(12.5))
                                            .font_weight(if host_online && install_succeeded == Some(true) {
                                                FontWeight::MEDIUM
                                            } else {
                                                FontWeight::NORMAL
                                            })
                                            .text_color(rgb(if host_online && install_succeeded == Some(true) {
                                                0xFFFFFF
                                            } else {
                                                t.text_dim
                                            }))
                                            .cursor_pointer()
                                            .hover(move |s| {
                                                if host_online && install_succeeded == Some(true) {
                                                    s.opacity(0.9)
                                                } else {
                                                    s.bg(rgb(t.sidebar_hover))
                                                }
                                            })
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.close_server_install_guide(true, cx);
                                            }))
                                            .child(if host_online && install_succeeded == Some(true) {
                                                lang.pick("Done", "完成")
                                            } else {
                                                lang.pick("Close", "关闭")
                                            }),
                                    ),
                            ),
                    ),
            )
    }

    pub(super) fn render_about_modal(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.theme;
        let lang = self.lang();
        let platform_label = format!("{} · {}", std::env::consts::OS, std::env::consts::ARCH);
        let update_btn_label = match &self.update_status {
            UpdateStatus::Available(rel) => format!(
                "{} v{}",
                lang.pick("Update", "更新至"),
                rel.version
            ),
            UpdateStatus::Downloaded(dl) => format!(
                "{} v{}",
                lang.pick("Install", "安装"),
                dl.update.version
            ),
            _ => lang.pick("Check for Updates", "检查更新").to_string(),
        };

        div()
            .id("about-backdrop")
            .absolute()
            .inset_0()
            .bg(rgba(if t.dark { 0x00000072 } else { 0x00000038 }))
            .flex()
            .items_center()
            .justify_center()
            .occlude()
            .on_scroll(|_, _, cx| cx.stop_propagation())
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.about_open = false;
                    cx.notify();
                }),
            )
            .child(
                div()
                    .id("about-card")
                    .w(px(340.0))
                    .p(px(24.0))
                    .rounded(px(14.0))
                    .bg(rgb(t.pane_bg))
                    .border_1()
                    .border_color(rgb(t.border))
                    .shadow_lg()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(10.0))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(retty_dino_icon(56.0))
                    .child(
                        div()
                            .text_size(px(19.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(t.text))
                            .child("Retty"),
                    )
                    .child(
                        div()
                            .px(px(9.0))
                            .py(px(2.5))
                            .rounded(px(999.0))
                            .bg(rgb(t.sidebar_hover))
                            .text_size(px(11.5))
                            .text_color(rgb(t.text_dim))
                            .child(format!("v{CURRENT_VERSION}  ·  {platform_label}")),
                    )
                    .child(
                        div()
                            .mt(px(2.0))
                            .text_center()
                            .text_size(px(12.5))
                            .line_height(px(18.0))
                            .text_color(rgb(t.text_dim))
                            .child(lang.pick(
                                "Cross-platform Rex & herdr-core terminal client built with Rust, GPUI, and libghostty-vt.",
                                "基于 Rust、GPUI 与 libghostty-vt 构建的跨平台 Rex / herdr-core 终端客户端。",
                            )),
                    )
                    .child(
                        div()
                            .id("about-github-link")
                            .px(px(10.0))
                            .py(px(4.5))
                            .rounded(px(7.0))
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .cursor_pointer()
                            .text_size(px(11.5))
                            .text_color(rgb(t.accent))
                            .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                            .tooltip(hover_tooltip(
                                lang.pick("Open on GitHub", "在 GitHub 中打开"),
                                None,
                                t,
                            ))
                            .on_click(|_, _, cx| {
                                cx.open_url("https://github.com/qiudaomao/Retty");
                            })
                            .child(rex_tinted_glyph("github", 13.5, t.accent))
                            .child("github.com/qiudaomao/Retty"),
                    )
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .items_center()
                            .justify_center()
                            .gap(px(8.0))
                            .mt(px(8.0))
                            .child(
                                div()
                                    .id("about-check-updates")
                                    .px(px(12.0))
                                    .py(px(6.5))
                                    .rounded(px(8.0))
                                    .bg(rgb(t.accent))
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(0xFFFFFF))
                                    .cursor_pointer()
                                    .hover(|s| s.opacity(0.9))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.open_check_for_updates(window, cx);
                                    }))
                                    .child(update_btn_label),
                            )
                            .child(
                                div()
                                    .id("about-recent-updates")
                                    .px(px(12.0))
                                    .py(px(6.5))
                                    .rounded(px(8.0))
                                    .bg(rgb(t.sidebar_hover))
                                    .border_1()
                                    .border_color(rgb(t.border_subtle))
                                    .text_size(px(12.0))
                                    .text_color(rgb(t.text))
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(rgb(t.sidebar_active)))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.open_recent_updates(cx);
                                    }))
                                    .child(lang.pick("Recent Updates", "更新日志")),
                            )
                            .child(
                                div()
                                    .id("about-close-btn")
                                    .px(px(12.0))
                                    .py(px(6.5))
                                    .rounded(px(8.0))
                                    .bg(rgb(t.sidebar_hover))
                                    .border_1()
                                    .border_color(rgb(t.border_subtle))
                                    .text_size(px(12.0))
                                    .text_color(rgb(t.text))
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(rgb(t.sidebar_active)))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.about_open = false;
                                        cx.notify();
                                    }))
                                    .child(lang.pick("Close", "关闭")),
                            ),
                    ),
            )
    }

    pub(super) fn render_recent_updates_modal(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.theme;
        let lang = self.lang();
        let is_zh = matches!(lang, Lang::Zh);
        let loading = self.recent_updates_loading;
        let error_msg = self.recent_updates_error.clone();
        let entries = self.recent_updates.clone();

        div()
            .id("recent-updates-backdrop")
            .absolute()
            .inset_0()
            .bg(rgba(0x00000066))
            .occlude()
            .flex()
            .items_center()
            .justify_center()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.recent_updates_open = false;
                    cx.notify();
                }),
            )
            .child(
                div()
                    .id("recent-updates-modal")
                    .w(px(560.0))
                    .max_h(px(580.0))
                    .rounded(px(14.0))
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
                            .px(px(18.0))
                            .py(px(13.0))
                            .border_b_1()
                            .border_color(rgb(t.border_subtle))
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(8.0))
                                    .child(
                                        div()
                                            .text_size(px(14.5))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(t.text))
                                            .child(lang.pick("Recent Updates", "最近更新")),
                                    )
                                    .child(
                                        div()
                                            .px(px(6.0))
                                            .py(px(1.5))
                                            .rounded(px(99.0))
                                            .bg(rgb(t.sidebar_hover))
                                            .text_size(px(10.5))
                                            .text_color(rgb(t.text_dim))
                                            .child(format!("v{CURRENT_VERSION}")),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.0))
                                    .child(
                                        div()
                                            .id("recent-updates-refresh")
                                            .px(px(8.0))
                                            .py(px(4.0))
                                            .rounded(px(6.0))
                                            .bg(rgb(t.pane_bg))
                                            .border_1()
                                            .border_color(rgb(t.border_subtle))
                                            .text_size(px(11.0))
                                            .text_color(rgb(if loading { t.text_faint } else { t.text_dim }))
                                            .when(!loading, |el| {
                                                el.cursor_pointer()
                                                    .hover(move |s| s.bg(rgb(t.sidebar_hover)).text_color(rgb(t.text)))
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.refresh_recent_updates(cx);
                                                    }))
                                            })
                                            .child(if loading {
                                                lang.pick("Loading…", "加载中…")
                                            } else {
                                                lang.pick("Refresh", "刷新")
                                            }),
                                    )
                                    .child(
                                        div()
                                            .id("recent-updates-close")
                                            .w(px(24.0))
                                            .h(px(24.0))
                                            .rounded(px(6.0))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .cursor_pointer()
                                            .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.recent_updates_open = false;
                                                cx.notify();
                                            }))
                                            .child(icon_close(t.text_dim, 12.0)),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .id("recent-updates-scroll")
                            .flex_1()
                            .min_h(px(0.0))
                            .overflow_y_scroll()
                            .p(px(14.0))
                            .flex()
                            .flex_col()
                            .gap(px(10.0))
                            .when(loading && entries.is_empty(), |el| {
                                el.child(
                                    div()
                                        .py(px(28.0))
                                        .flex()
                                        .justify_center()
                                        .text_size(px(12.0))
                                        .text_color(rgb(t.text_dim))
                                        .child(lang.pick(
                                            "Loading recent releases from GitHub…",
                                            "正在从 GitHub 加载更新日志…",
                                        )),
                                )
                            })
                            .when_some(error_msg, |el, err| {
                                el.child(
                                    div()
                                        .p(px(12.0))
                                        .rounded(px(9.0))
                                        .bg(rgba((t.error << 8) | 0x1A))
                                        .border_1()
                                        .border_color(rgba((t.error << 8) | 0x55))
                                        .text_size(px(11.5))
                                        .text_color(rgb(t.error))
                                        .child(err),
                                )
                            })
                            .children(entries.into_iter().enumerate().map(|(idx, entry)| {
                                let is_current = entry.version == CURRENT_VERSION;
                                let is_newer = crate::updater::is_newer_version(
                                    CURRENT_VERSION,
                                    &entry.version,
                                );
                                let localized = crate::updater::select_localized_release_notes(
                                    &entry.notes,
                                    is_zh,
                                );
                                let open_url = entry.html_url.clone();
                                let tag = entry.tag_name.clone();
                                let date = entry.published_at.clone();

                                div()
                                    .w_full()
                                    .rounded(px(10.0))
                                    .bg(rgb(t.pane_bg))
                                    .border_1()
                                    .border_color(rgb(if is_current {
                                        t.accent
                                    } else {
                                        t.border_subtle
                                    }))
                                    .p(px(12.0))
                                    .flex()
                                    .flex_col()
                                    .gap(px(6.0))
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .justify_between()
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
                                                            .child(tag),
                                                    )
                                                    .when(is_current, |row| {
                                                        row.child(
                                                            div()
                                                                .px(px(6.0))
                                                                .py(px(1.0))
                                                                .rounded(px(99.0))
                                                                .bg(rgba((t.accent << 8) | 0x26))
                                                                .text_size(px(10.0))
                                                                .font_weight(FontWeight::MEDIUM)
                                                                .text_color(rgb(t.accent))
                                                                .child(lang.pick("Current", "当前")),
                                                        )
                                                    })
                                                    .when(!is_current && idx == 0 && is_newer, |row| {
                                                        row.child(
                                                            div()
                                                                .px(px(6.0))
                                                                .py(px(1.0))
                                                                .rounded(px(99.0))
                                                                .bg(rgba((t.online << 8) | 0x26))
                                                                .text_size(px(10.0))
                                                                .font_weight(FontWeight::MEDIUM)
                                                                .text_color(rgb(t.online))
                                                                .child(lang.pick("Latest", "最新")),
                                                        )
                                                    })
                                                    .when(!date.is_empty(), |row| {
                                                        row.child(
                                                            div()
                                                                .text_size(px(10.5))
                                                                .text_color(rgb(t.text_faint))
                                                                .child(date),
                                                        )
                                                    }),
                                            )
                                            .when(!open_url.is_empty(), |row| {
                                                row.child(
                                                    div()
                                                        .id(SharedString::from(format!(
                                                            "recent-update-link-{idx}"
                                                        )))
                                                        .px(px(6.0))
                                                        .py(px(2.0))
                                                        .rounded(px(5.0))
                                                        .cursor_pointer()
                                                        .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                                        .text_size(px(10.5))
                                                        .text_color(rgb(t.accent))
                                                        .on_click(move |_, _, cx| {
                                                            cx.open_url(&open_url);
                                                        })
                                                        .child("GitHub ↗"),
                                                )
                                            }),
                                    )
                                    .when(!localized.is_empty(), |card| {
                                        let mono_font = SharedString::from(self.config.font_family.clone());
                                        card.child(agent_chat::render_compact_markdown(
                                            &localized,
                                            t,
                                            mono_font,
                                        ))
                                    })
                            })),
                    ),
            )
    }

    pub(super) fn render_context_menu(
        &self,
        menu: ContextMenuState,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let t = self.theme;
        let lang = self.lang();
        let vp = window.viewport_size();
        let menu_w = match &menu.kind {
            ContextMenuKind::AppMenu => 204.0f32,
            _ => 186.0f32,
        };
        let est_h = match &menu.kind {
            ContextMenuKind::Pane { .. } => 210.0f32,
            ContextMenuKind::AppMenu => 154.0f32,
            ContextMenuKind::Session { git_repo, .. } => if git_repo.is_some() { 156.0f32 } else { 124.0f32 },
            ContextMenuKind::Worktree { is_main, .. } => if *is_main { 114.0f32 } else { 152.0f32 },
            _ => 84.0f32,
        };
        let x = f32::from(menu.position.x)
            .min((f32::from(vp.width) - menu_w - 8.0).max(8.0))
            .max(8.0);
        let y = f32::from(menu.position.y)
            .min((f32::from(vp.height) - est_h - 8.0).max(8.0))
            .max(8.0);

        let ctx_item = |id: &'static str,
                        label: &'static str,
                        danger: bool,
                        t: Theme,
                        on_click: Box<dyn Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App)>| {
            div()
                .id(id)
                .w_full()
                .px(px(10.0))
                .py(px(6.5))
                .rounded(px(7.0))
                .cursor_pointer()
                .text_size(px(12.5))
                .text_color(rgb(if danger { t.error } else { t.text }))
                .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(move |ev, w, cx| {
                    cx.stop_propagation();
                    on_click(ev, w, cx);
                })
                .child(label)
        };

        let items: Vec<AnyElement> = match menu.kind {
            ContextMenuKind::AppMenu => {
                let sc_settings = self.shortcut_hint(AppAction::OpenSettings);
                let has_update = matches!(
                    self.update_status,
                    UpdateStatus::Available(_) | UpdateStatus::Downloaded(_)
                );
                let sep = || {
                    div()
                        .w_full()
                        .h(px(1.0))
                        .my(px(3.0))
                        .bg(rgb(t.border_subtle))
                        .into_any_element()
                };
                vec![
                    ctx_item(
                        "ctx-app-about",
                        lang.pick("About Retty", "关于 Retty"),
                        false,
                        t,
                        Box::new(cx.listener(|this, _, _, cx| {
                            this.open_about_modal(cx);
                        })),
                    )
                    .into_any_element(),
                    div()
                        .id("ctx-app-check-update")
                        .w_full()
                        .px(px(10.0))
                        .py(px(6.5))
                        .rounded(px(7.0))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .justify_between()
                        .text_size(px(12.5))
                        .text_color(rgb(t.text))
                        .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(|this, _, window, cx| {
                            cx.stop_propagation();
                            this.open_check_for_updates(window, cx);
                        }))
                        .child(lang.pick("Check for Updates…", "检查更新…"))
                        .when(has_update, |el| {
                            el.child(
                                div()
                                    .w(px(6.5))
                                    .h(px(6.5))
                                    .rounded(px(999.0))
                                    .bg(rgb(t.accent)),
                            )
                        })
                        .into_any_element(),
                    sep(),
                    div()
                        .id("ctx-app-settings")
                        .w_full()
                        .px(px(10.0))
                        .py(px(6.5))
                        .rounded(px(7.0))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .justify_between()
                        .text_size(px(12.5))
                        .text_color(rgb(t.text))
                        .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(|this, _, window, cx| {
                            cx.stop_propagation();
                            this.context_menu = None;
                            this.open_settings(SettingsTab::General, window, cx);
                        }))
                        .child(lang.pick("Settings…", "设置…"))
                        .when_some(sc_settings, |el, hint| {
                            el.child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(rgb(t.text_dim))
                                    .child(hint),
                            )
                        })
                        .into_any_element(),
                    sep(),
                    div()
                        .id("ctx-app-quit")
                        .w_full()
                        .px(px(10.0))
                        .py(px(6.5))
                        .rounded(px(7.0))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .justify_between()
                        .text_size(px(12.5))
                        .text_color(rgb(t.error))
                        .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(|this, _, _, cx| {
                            cx.stop_propagation();
                            this.context_menu = None;
                            cx.quit();
                        }))
                        .child(lang.pick("Quit Retty", "退出 Retty"))
                        .child(
                            div()
                                .text_size(px(11.0))
                                .text_color(rgb(t.text_dim))
                                .child("Alt+F4"),
                        )
                        .into_any_element(),
                ]
            }
            ContextMenuKind::Session {
                host_id,
                session_id,
                current_label,
                git_repo,
            } => {
                let hid_r = host_id.clone();
                let sid_r = session_id.clone();
                let hid_n = host_id.clone();
                let sid_n = session_id.clone();
                let mut rows = vec![
                    ctx_item(
                        "ctx-rename-sess",
                        lang.pick("Rename Session…", "重命名会话…"),
                        false,
                        t,
                        Box::new(cx.listener(move |this, _, window, cx| {
                            this.open_rename_dialog(
                                RenameTarget::Session {
                                    host_id: hid_r.clone(),
                                    session_id: sid_r.clone(),
                                },
                                current_label.clone(),
                                window,
                                cx,
                            );
                        })),
                    )
                    .into_any_element(),
                    ctx_item(
                        "ctx-sess-new-tab",
                        lang.pick("New Tab", "新建标签页"),
                        false,
                        t,
                        Box::new(cx.listener(move |this, _, _, cx| {
                            this.context_menu = None;
                            let shell = this.default_shell_for_host(&hid_n);
                            this.pending_focus_new_window = Some((hid_n.clone(), sid_n.clone()));
                            this.backend.send(HostCommand::NewWindow {
                                host_id: hid_n.clone(),
                                session_id: sid_n.clone(),
                                anchor_block_id: this.focused_block_id.clone(),
                                shell,
                            });
                            cx.notify();
                        })),
                    )
                    .into_any_element(),
                ];
                if let Some((repo_root, repo_name)) = git_repo {
                    let hid_wt = host_id.clone();
                    let sid_wt = session_id.clone();
                    rows.push(
                        ctx_item(
                            "ctx-sess-new-wt",
                            lang.pick("New Worktree…", "新建 Worktree…"),
                            false,
                            t,
                            Box::new(cx.listener(move |this, _, window, cx| {
                                this.open_create_worktree_modal(
                                    hid_wt.clone(),
                                    sid_wt.clone(),
                                    repo_root.clone(),
                                    repo_name.clone(),
                                    window,
                                    cx,
                                );
                            })),
                        )
                        .into_any_element(),
                    );
                }
                rows.push(
                    div()
                        .w_full()
                        .h(px(1.0))
                        .my(px(3.0))
                        .bg(rgb(t.border_subtle))
                        .into_any_element(),
                );
                rows.push(
                    ctx_item(
                        "ctx-close-sess",
                        lang.pick("Close Session", "关闭会话"),
                        true,
                        t,
                        Box::new(cx.listener(move |this, _, _, cx| {
                            this.context_menu = None;
                            this.backend.send(HostCommand::CloseSession {
                                host_id: host_id.clone(),
                                session_id: session_id.clone(),
                            });
                            cx.notify();
                        })),
                    )
                    .into_any_element(),
                );
                rows
            }
            ContextMenuKind::Worktree {
                host_id,
                session_id,
                repo_root,
                repo_name,
                worktree_path,
                dir_name,
                branch,
                is_main,
                tab_count,
            } => {
                let hid_open = host_id.clone();
                let sid_open = session_id.clone();
                let path_open = worktree_path.clone();
                let hid_new = host_id.clone();
                let sid_new = session_id.clone();
                let root_new = repo_root.clone();
                let name_new = repo_name.clone();
                let hid_ref = host_id.clone();
                let root_ref = repo_root.clone();
                let mut rows = vec![
                    ctx_item(
                        "ctx-wt-open-tab",
                        lang.pick("New Tab in Worktree", "在此 Worktree 新建标签页"),
                        false,
                        t,
                        Box::new(cx.listener(move |this, _, _, cx| {
                            this.context_menu = None;
                            this.select_session(hid_open.clone(), sid_open.clone(), cx);
                            this.pending_focus_new_window = Some((hid_open.clone(), sid_open.clone()));
                            let shell = this.default_shell_for_host(&hid_open);
                            this.backend.send(HostCommand::NewWindowAtCwd {
                                host_id: hid_open.clone(),
                                session_id: sid_open.clone(),
                                cwd: path_open.clone(),
                                shell,
                            });
                            cx.notify();
                        })),
                    )
                    .into_any_element(),
                    ctx_item(
                        "ctx-wt-create",
                        lang.pick("New Worktree…", "新建 Worktree…"),
                        false,
                        t,
                        Box::new(cx.listener(move |this, _, window, cx| {
                            this.open_create_worktree_modal(
                                hid_new.clone(),
                                sid_new.clone(),
                                root_new.clone(),
                                name_new.clone(),
                                window,
                                cx,
                            );
                        })),
                    )
                    .into_any_element(),
                    ctx_item(
                        "ctx-wt-refresh",
                        lang.pick("Refresh Worktrees", "刷新 Worktree"),
                        false,
                        t,
                        Box::new(cx.listener(move |this, _, _, cx| {
                            this.context_menu = None;
                            this.backend.send(HostCommand::RefreshWorktrees {
                                host_id: hid_ref.clone(),
                                cwd: root_ref.clone(),
                            });
                            cx.notify();
                        })),
                    )
                    .into_any_element(),
                ];
                if !is_main {
                    rows.push(
                        div()
                            .w_full()
                            .h(px(1.0))
                            .my(px(3.0))
                            .bg(rgb(t.border_subtle))
                            .into_any_element(),
                    );
                    rows.push(
                        ctx_item(
                            "ctx-wt-delete",
                            lang.pick("Delete Worktree…", "删除 Worktree…"),
                            true,
                            t,
                            Box::new(cx.listener(move |this, _, _, cx| {
                                this.open_delete_worktree_modal(
                                    host_id.clone(),
                                    session_id.clone(),
                                    repo_root.clone(),
                                    worktree_path.clone(),
                                    dir_name.clone(),
                                    branch.clone(),
                                    tab_count,
                                    cx,
                                );
                            })),
                        )
                        .into_any_element(),
                    );
                }
                rows
            }
            ContextMenuKind::Tab {
                host_id,
                session_id,
                window_id,
                current_label,
                title,
                program,
            } => {
                let hid_r = host_id.clone();
                let sid_r = session_id.clone();
                let wid_r = window_id.clone();
                vec![
                    ctx_item(
                        "ctx-rename-tab",
                        lang.pick("Rename Tab…", "重命名标签页…"),
                        false,
                        t,
                        Box::new(cx.listener(move |this, _, window, cx| {
                            this.open_rename_dialog(
                                RenameTarget::Window {
                                    host_id: hid_r.clone(),
                                    session_id: sid_r.clone(),
                                    window_id: wid_r.clone(),
                                },
                                current_label.clone(),
                                window,
                                cx,
                            );
                        })),
                    )
                    .into_any_element(),
                    ctx_item(
                        "ctx-close-tab",
                        lang.pick("Close Tab", "关闭标签页"),
                        true,
                        t,
                        Box::new(cx.listener(move |this, _, _, cx| {
                            this.context_menu = None;
                            this.close_window_animated(
                                host_id.clone(),
                                session_id.clone(),
                                window_id.clone(),
                                title.clone(),
                                program.clone(),
                                cx,
                            );
                        })),
                    )
                    .into_any_element(),
                ]
            }
            ContextMenuKind::Pane {
                host_id,
                session_id,
                window_id,
                block_id,
                current_label,
                is_floating,
                can_float,
                anchor_tiled_block_id,
            } => {
                let hid_r = host_id.clone();
                let sid_r = session_id.clone();
                let bid_r = block_id.clone();
                let hid_f = host_id.clone();
                let sid_f = session_id.clone();
                let wid_f = window_id.clone();
                let bid_f = block_id.clone();
                let hid_sh = host_id.clone();
                let sid_sh = session_id.clone();
                let bid_sh = block_id.clone();
                let hid_sv = host_id.clone();
                let sid_sv = session_id.clone();
                let bid_sv = block_id.clone();
                let hid_clr = host_id.clone();
                let sid_clr = session_id.clone();
                let bid_clr = block_id.clone();
                let mut pane_items = vec![
                    ctx_item(
                        "ctx-rename-pane",
                        lang.pick("Rename Pane…", "重命名窗格…"),
                        false,
                        t,
                        Box::new(cx.listener(move |this, _, window, cx| {
                            this.open_rename_dialog(
                                RenameTarget::Block {
                                    host_id: hid_r.clone(),
                                    session_id: sid_r.clone(),
                                    block_id: bid_r.clone(),
                                },
                                current_label.clone(),
                                window,
                                cx,
                            );
                        })),
                    )
                    .into_any_element(),
                ];
                if can_float {
                    pane_items.push(
                        ctx_item(
                            "ctx-float-pane",
                            if is_floating {
                                lang.pick("Dock to Tiled Layout", "停靠到平铺布局")
                            } else {
                                lang.pick("Float Pane", "悬浮窗格")
                            },
                            false,
                            t,
                            Box::new(cx.listener(move |this, _, _, cx| {
                                this.context_menu = None;
                                if is_floating {
                                    this.backend.send(HostCommand::UnfloatBlock {
                                        host_id: hid_f.clone(),
                                        session_id: sid_f.clone(),
                                        block_id: bid_f.clone(),
                                        anchor_tiled_block_id: anchor_tiled_block_id.clone(),
                                    });
                                } else {
                                    this.backend.send(HostCommand::FloatBlock {
                                        host_id: hid_f.clone(),
                                        session_id: sid_f.clone(),
                                        window_id: Some(wid_f.clone()),
                                        block_id: bid_f.clone(),
                                    });
                                }
                                cx.notify();
                            })),
                        )
                        .into_any_element(),
                    );
                }
                pane_items.extend([
                    ctx_item(
                        "ctx-split-h",
                        lang.pick("Split Pane Right", "向右分屏"),
                        false,
                        t,
                        Box::new(cx.listener(move |this, _, _, cx| {
                            this.context_menu = None;
                            let shell = this.default_shell_for_host(&hid_sh);
                            this.pending_focus_new_block = Some((hid_sh.clone(), sid_sh.clone()));
                            this.backend.send(HostCommand::SplitBlock {
                                host_id: hid_sh.clone(),
                                session_id: sid_sh.clone(),
                                anchor_block_id: bid_sh.clone(),
                                direction: "horizontal".into(),
                                shell,
                            });
                            cx.notify();
                        })),
                    )
                    .into_any_element(),
                    ctx_item(
                        "ctx-split-v",
                        lang.pick("Split Pane Down", "向下分屏"),
                        false,
                        t,
                        Box::new(cx.listener(move |this, _, _, cx| {
                            this.context_menu = None;
                            let shell = this.default_shell_for_host(&hid_sv);
                            this.pending_focus_new_block = Some((hid_sv.clone(), sid_sv.clone()));
                            this.backend.send(HostCommand::SplitBlock {
                                host_id: hid_sv.clone(),
                                session_id: sid_sv.clone(),
                                anchor_block_id: bid_sv.clone(),
                                direction: "vertical".into(),
                                shell,
                            });
                            cx.notify();
                        })),
                    )
                    .into_any_element(),
                    ctx_item(
                        "ctx-clear-pane",
                        lang.pick("Clear Terminal", "清除终端"),
                        false,
                        t,
                        Box::new(cx.listener(move |this, _, _, cx| {
                            this.context_menu = None;
                            this.backend.send(HostCommand::ClearBlock {
                                host_id: hid_clr.clone(),
                                session_id: sid_clr.clone(),
                                block_id: bid_clr.clone(),
                            });
                            cx.notify();
                        })),
                    )
                    .into_any_element(),
                    ctx_item(
                        "ctx-close-pane",
                        lang.pick("Close Pane", "关闭窗格"),
                        true,
                        t,
                        Box::new(cx.listener(move |this, _, _, cx| {
                            this.context_menu = None;
                            this.close_block_animated(
                                host_id.clone(),
                                session_id.clone(),
                                block_id.clone(),
                                cx,
                            );
                        })),
                    )
                    .into_any_element(),
                ]);
                pane_items
            }
        };

        div()
            .id("context-menu-backdrop")
            .absolute()
            .inset_0()
            .occlude()
            .on_scroll(|_, _, cx| cx.stop_propagation())
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.context_menu = None;
                    cx.notify();
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, _, _, cx| {
                    this.context_menu = None;
                    cx.notify();
                }),
            )
            .child(
                div()
                    .id("context-menu-card")
                    .absolute()
                    .left(px(x))
                    .top(px(y))
                    .w(px(menu_w))
                    .p(px(5.0))
                    .rounded(px(11.0))
                    .bg(rgb(t.sidebar_bg))
                    .border_1()
                    .border_color(rgb(t.border))
                    .shadow_lg()
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                    .children(items),
            )
    }

    pub(super) fn render_rename_dialog(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.theme;
        let lang = self.lang();
        let Some(ref dlg) = self.rename_dialog else {
            return div().id("rename-empty").into_any_element();
        };
        let title = match &dlg.target {
            RenameTarget::Session { .. } => lang.pick("Rename Session", "重命名会话"),
            RenameTarget::Window { .. } => lang.pick("Rename Tab", "重命名标签页"),
            RenameTarget::Block { .. } => lang.pick("Rename Pane", "重命名窗格"),
        };
        let target_save = dlg.target.clone();
        let input_entity = dlg.input.clone();
        let input_for_save = dlg.input.clone();

        div()
            .id("rename-backdrop")
            .absolute()
            .inset_0()
            .bg(rgba(0x00000055))
            .occlude()
            .on_scroll(|_, _, cx| cx.stop_propagation())
            .flex()
            .items_center()
            .justify_center()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.rename_dialog = None;
                    cx.notify();
                }),
            )
            .child(
                div()
                    .id("rename-modal-card")
                    .w(px(360.0))
                    .p(px(18.0))
                    .rounded(px(14.0))
                    .bg(rgb(t.sidebar_bg))
                    .border_1()
                    .border_color(rgb(t.border))
                    .shadow_lg()
                    .flex()
                    .flex_col()
                    .gap(px(12.0))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        div()
                            .text_size(px(14.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(t.text))
                            .child(title),
                    )
                    .child(input_entity)
                    .child(
                        div()
                            .text_size(px(11.0))
                            .text_color(rgb(t.text_faint))
                            .child(lang.pick(
                                "Press Enter to save · Esc to cancel · Leave empty to reset",
                                "按回车保存 · Esc 取消 · 留空恢复默认名称",
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_end()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .id("rename-cancel-btn")
                                    .px(px(12.0))
                                    .py(px(6.0))
                                    .rounded(px(8.0))
                                    .bg(rgb(t.sidebar_hover))
                                    .text_size(px(12.0))
                                    .text_color(rgb(t.text_dim))
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(rgb(t.sidebar_active)).text_color(rgb(t.text)))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.rename_dialog = None;
                                        cx.notify();
                                    }))
                                    .child(lang.pick("Cancel", "取消")),
                            )
                            .child(
                                div()
                                    .id("rename-save-btn")
                                    .px(px(14.0))
                                    .py(px(6.0))
                                    .rounded(px(8.0))
                                    .bg(rgb(t.accent))
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(0xFFFFFF))
                                    .cursor_pointer()
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        let val = input_for_save.read(cx).text.clone();
                                        this.commit_rename(target_save.clone(), val, cx);
                                    }))
                                    .child(lang.pick("Save", "保存")),
                            ),
                    ),
            )
            .into_any_element()
    }

    pub(super) fn render_worktree_modal(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.theme;
        let lang = self.lang();
        let Some(ref modal) = self.worktree_modal else {
            return div().into_any_element();
        };

        let checkbox_row = |id: &'static str,
                            checked: bool,
                            label: String,
                            t: Theme,
                            on_toggle: Box<dyn Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App)>| {
            div()
                .id(id)
                .flex()
                .items_center()
                .gap(px(8.0))
                .cursor_pointer()
                .on_click(move |ev, w, cx| {
                    cx.stop_propagation();
                    on_toggle(ev, w, cx);
                })
                .child(
                    div()
                        .w(px(15.0))
                        .h(px(15.0))
                        .rounded(px(4.0))
                        .border_1()
                        .border_color(rgb(if checked { t.accent } else { t.border }))
                        .when(checked, |el| el.bg(rgb(t.accent)))
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(10.0))
                        .text_color(rgb(0xFFFFFF))
                        .child(if checked { "✓" } else { "" }),
                )
                .child(
                    div()
                        .text_size(px(12.0))
                        .text_color(rgb(t.text_dim))
                        .child(label),
                )
        };

        let card: AnyElement = match modal {
            WorktreeModalState::Create {
                repo_root,
                repo_name,
                branch_input,
                path_input,
                open_in_new_tab,
                submitting,
                error,
                ..
            } => {
                let submitting = *submitting;
                let open_in_new_tab = *open_in_new_tab;
                div()
                    .w(px(420.0))
                    .p(px(18.0))
                    .rounded(px(14.0))
                    .bg(rgb(t.sidebar_bg))
                    .border_1()
                    .border_color(rgb(t.border))
                    .shadow_lg()
                    .flex()
                    .flex_col()
                    .gap(px(12.0))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .child(
                                div()
                                    .text_size(px(14.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(t.text))
                                    .child(format!(
                                        "{} · {}",
                                        lang.pick("New Git Worktree", "新建 Git Worktree"),
                                        repo_name
                                    )),
                            )
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(rgb(t.text_faint))
                                    .truncate()
                                    .child(repo_root.clone()),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(5.0))
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(t.text_dim))
                                    .child(lang.pick(
                                        "Branch name (new or existing)",
                                        "分支名（新分支或已有分支）",
                                    )),
                            )
                            .child(branch_input.clone()),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(5.0))
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(t.text_dim))
                                    .child(lang.pick("Worktree directory path", "Worktree 目录路径")),
                            )
                            .child(path_input.clone()),
                    )
                    .child(checkbox_row(
                        "wt-create-open-tab",
                        open_in_new_tab,
                        lang.pick("Open a new tab in this worktree", "创建后在新标签页中打开")
                            .to_string(),
                        t,
                        Box::new(cx.listener(|this, _, _, cx| {
                            if let Some(WorktreeModalState::Create {
                                ref mut open_in_new_tab,
                                ..
                            }) = this.worktree_modal
                            {
                                *open_in_new_tab = !*open_in_new_tab;
                                cx.notify();
                            }
                        })),
                    ))
                    .when_some(error.clone(), |el, err| {
                        el.child(
                            div()
                                .p(px(8.0))
                                .rounded(px(7.0))
                                .bg(rgba((t.error << 8) | 0x1E))
                                .border_1()
                                .border_color(rgba((t.error << 8) | 0x66))
                                .text_size(px(11.5))
                                .text_color(rgb(t.error))
                                .child(err),
                        )
                    })
                    .child(
                        div()
                            .flex()
                            .justify_end()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .id("wt-create-cancel")
                                    .px(px(12.0))
                                    .py(px(6.0))
                                    .rounded(px(8.0))
                                    .border_1()
                                    .border_color(rgb(t.border))
                                    .text_size(px(12.0))
                                    .text_color(rgb(t.text_dim))
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.worktree_modal = None;
                                        cx.notify();
                                    }))
                                    .child(lang.pick("Cancel", "取消")),
                            )
                            .child(
                                div()
                                    .id("wt-create-submit")
                                    .px(px(14.0))
                                    .py(px(6.0))
                                    .rounded(px(8.0))
                                    .bg(rgb(t.accent))
                                    .when(submitting, |el| el.opacity(0.6))
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(0xFFFFFF))
                                    .cursor_pointer()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.submit_worktree_modal(cx);
                                    }))
                                    .child(if submitting {
                                        lang.pick("Creating…", "正在创建…")
                                    } else {
                                        lang.pick("Create Worktree", "创建 Worktree")
                                    }),
                            ),
                    )
                    .into_any_element()
            }
            WorktreeModalState::Delete {
                worktree_path,
                dir_name,
                branch,
                tab_count,
                force,
                close_tabs,
                submitting,
                error,
                ..
            } => {
                let submitting = *submitting;
                let force = *force;
                let close_tabs = *close_tabs;
                let tab_count = *tab_count;
                div()
                    .w(px(410.0))
                    .p(px(18.0))
                    .rounded(px(14.0))
                    .bg(rgb(t.sidebar_bg))
                    .border_1()
                    .border_color(rgb(t.border))
                    .shadow_lg()
                    .flex()
                    .flex_col()
                    .gap(px(12.0))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        div()
                            .text_size(px(14.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(t.text))
                            .child(lang.pick("Delete Git Worktree", "删除 Git Worktree")),
                    )
                    .child(
                        div()
                            .p(px(10.0))
                            .rounded(px(8.0))
                            .bg(rgb(t.pane_bg))
                            .border_1()
                            .border_color(rgb(t.border_subtle))
                            .flex()
                            .flex_col()
                            .gap(px(4.0))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.0))
                                    .child(
                                        div()
                                            .text_size(px(12.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(rgb(t.text))
                                            .child(dir_name.clone()),
                                    )
                                    .child(
                                        div()
                                            .px(px(6.0))
                                            .py(px(1.0))
                                            .rounded(px(4.0))
                                            .bg(rgba((t.accent << 8) | 0x22))
                                            .text_size(px(10.5))
                                            .text_color(rgb(t.accent))
                                            .child(format!("⎇ {branch}")),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(rgb(t.text_dim))
                                    .child(worktree_path.clone()),
                            ),
                    )
                    .when(tab_count > 0, |el| {
                        let lbl = match lang {
                            Lang::En => format!("Also close {tab_count} open tab(s) in this worktree"),
                            Lang::Zh => format!("同时关闭该 Worktree 下的 {tab_count} 个已打开标签页"),
                        };
                        el.child(checkbox_row(
                            "wt-del-close-tabs",
                            close_tabs,
                            lbl,
                            t,
                            Box::new(cx.listener(|this, _, _, cx| {
                                if let Some(WorktreeModalState::Delete {
                                    ref mut close_tabs,
                                    ..
                                }) = this.worktree_modal
                                {
                                    *close_tabs = !*close_tabs;
                                    cx.notify();
                                }
                            })),
                        ))
                    })
                    .child(checkbox_row(
                        "wt-del-force",
                        force,
                        lang.pick(
                            "Force remove (--force, discard uncommitted changes)",
                            "强制删除（--force，丢弃未提交的本地修改）",
                        )
                        .to_string(),
                        t,
                        Box::new(cx.listener(|this, _, _, cx| {
                            if let Some(WorktreeModalState::Delete {
                                ref mut force,
                                ..
                            }) = this.worktree_modal
                            {
                                *force = !*force;
                                cx.notify();
                            }
                        })),
                    ))
                    .when_some(error.clone(), |el, err| {
                        el.child(
                            div()
                                .p(px(8.0))
                                .rounded(px(7.0))
                                .bg(rgba((t.error << 8) | 0x1E))
                                .border_1()
                                .border_color(rgba((t.error << 8) | 0x66))
                                .text_size(px(11.5))
                                .text_color(rgb(t.error))
                                .child(err),
                        )
                    })
                    .child(
                        div()
                            .flex()
                            .justify_end()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .id("wt-del-cancel")
                                    .px(px(12.0))
                                    .py(px(6.0))
                                    .rounded(px(8.0))
                                    .border_1()
                                    .border_color(rgb(t.border))
                                    .text_size(px(12.0))
                                    .text_color(rgb(t.text_dim))
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.worktree_modal = None;
                                        cx.notify();
                                    }))
                                    .child(lang.pick("Cancel", "取消")),
                            )
                            .child(
                                div()
                                    .id("wt-del-submit")
                                    .px(px(14.0))
                                    .py(px(6.0))
                                    .rounded(px(8.0))
                                    .bg(rgb(t.error))
                                    .when(submitting, |el| el.opacity(0.6))
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(0xFFFFFF))
                                    .cursor_pointer()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.submit_worktree_modal(cx);
                                    }))
                                    .child(if submitting {
                                        lang.pick("Deleting…", "正在删除…")
                                    } else {
                                        lang.pick("Delete Worktree", "删除 Worktree")
                                    }),
                            ),
                    )
                    .into_any_element()
            }
        };

        div()
            .id("worktree-modal-backdrop")
            .absolute()
            .inset_0()
            .occlude()
            .bg(rgba(0x00000066))
            .flex()
            .items_center()
            .justify_center()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.worktree_modal = None;
                    cx.notify();
                }),
            )
            .child(card)
            .into_any_element()
    }

    pub(super) fn render_image_preview_modal(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(ref preview) = self.image_preview else {
            return div().into_any_element();
        };
        let t = self.theme;
        let lang = self.lang();
        let vp = window.viewport_size();
        let max_modal_w = (f32::from(vp.width) - 64.0).clamp(360.0, 1180.0);
        let max_modal_h = (f32::from(vp.height) - 64.0).clamp(280.0, 860.0);
        let stage_w = (max_modal_w - 32.0).max(240.0);
        let stage_h = (max_modal_h - 92.0).max(180.0);

        let title = preview.title.clone();
        let host_label = preview.host_label.clone();
        let source_label = preview.source_label.clone();
        let source_for_copy = source_label.clone();
        let open_url = preview.open_url.clone();
        let zoom = preview.zoom;

        let meta_badge: Option<String> = match &preview.status {
            ImagePreviewStatus::Ready(img) => Some(format!(
                "{}×{} · {}",
                img.width,
                img.height,
                crate::image_preview::format_byte_size(img.byte_len)
            )),
            _ => None,
        };

        let zoom_label = match zoom {
            None => lang.pick("Fit", "适应").to_string(),
            Some(z) => format!("{}%", (z * 100.0).round() as i32),
        };

        let body: AnyElement = match &preview.status {
            ImagePreviewStatus::Loading => div()
                .size_full()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(8.0))
                .child(
                    div()
                        .text_size(px(13.0))
                        .text_color(rgb(t.text_dim))
                        .child(lang.pick("Loading image…", "正在加载图片…")),
                )
                .child(
                    div()
                        .max_w(px(stage_w - 40.0))
                        .text_size(px(11.0))
                        .text_color(rgb(t.text_faint))
                        .truncate()
                        .child(source_label.clone()),
                )
                .into_any_element(),
            ImagePreviewStatus::Error(err) => {
                let err_text = crate::image_preview::format_image_preview_error(err, lang);
                div()
                    .size_full()
                    .p(px(24.0))
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(px(8.0))
                    .child(
                        div()
                            .text_size(px(13.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(t.error))
                            .child(lang.pick("Could not preview image", "无法预览图片")),
                    )
                    .child(
                        div()
                            .max_w(px(stage_w - 40.0))
                            .text_center()
                            .text_size(px(11.5))
                            .text_color(rgb(t.text_dim))
                            .child(err_text),
                    )
                    .child(
                        div()
                            .max_w(px(stage_w - 40.0))
                            .text_size(px(10.5))
                            .text_color(rgb(t.text_faint))
                            .truncate()
                            .child(source_label.clone()),
                    )
                    .into_any_element()
            }
            ImagePreviewStatus::Ready(decoded) => {
                let nat_w = decoded.width.max(1) as f32;
                let nat_h = decoded.height.max(1) as f32;
                let (draw_w, draw_h) = match zoom {
                    None => {
                        let scale = (stage_w / nat_w).min(stage_h / nat_h).min(1.0);
                        ((nat_w * scale).max(1.0), (nat_h * scale).max(1.0))
                    }
                    Some(z) => ((nat_w * z).max(1.0), (nat_h * z).max(1.0)),
                };
                div()
                    .id("img-preview-scroll")
                    .size_full()
                    .overflow_scroll()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        gpui::img(decoded.image.clone())
                            .w(px(draw_w))
                            .h(px(draw_h))
                            .rounded(px(6.0))
                            .shadow_md(),
                    )
                    .into_any_element()
            }
        };

        div()
            .id("img-preview-backdrop")
            .occlude()
            .absolute()
            .inset_0()
            .bg(rgba(0x00000088))
            .flex()
            .items_center()
            .justify_center()
            .on_scroll(|_, _, cx| cx.stop_propagation())
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.image_preview = None;
                    cx.notify();
                }),
            )
            .child(
                div()
                    .w(px(max_modal_w))
                    .h(px(max_modal_h))
                    .rounded(px(14.0))
                    .bg(rgb(t.sidebar_bg))
                    .border_1()
                    .border_color(rgb(t.border))
                    .shadow_lg()
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    // Header bar
                    .child(
                        div()
                            .h(px(44.0))
                            .px(px(14.0))
                            .border_b_1()
                            .border_color(rgb(t.border_subtle))
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(10.0))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .flex()
                                    .items_center()
                                    .gap(px(8.0))
                                    .child(
                                        div()
                                            .text_size(px(13.0))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(t.text))
                                            .truncate()
                                            .child(title),
                                    )
                                    .child(
                                        div()
                                            .flex_shrink_0()
                                            .px(px(6.0))
                                            .py(px(1.5))
                                            .rounded(px(5.0))
                                            .bg(rgb(t.sidebar_active))
                                            .text_size(px(10.5))
                                            .text_color(rgb(t.text_dim))
                                            .child(host_label),
                                    )
                                    .when_some(meta_badge, |row, meta| {
                                        row.child(
                                            div()
                                                .flex_shrink_0()
                                                .text_size(px(11.0))
                                                .text_color(rgb(t.text_faint))
                                                .child(meta),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .flex()
                                    .items_center()
                                    .gap(px(5.0))
                                    .child(
                                        div()
                                            .id("img-zoom-out")
                                            .w(px(24.0))
                                            .h(px(24.0))
                                            .rounded(px(6.0))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .cursor_pointer()
                                            .text_size(px(13.0))
                                            .text_color(rgb(t.text_dim))
                                            .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                if let Some(ref mut st) = this.image_preview {
                                                    st.zoom = Some(
                                                        (st.zoom.unwrap_or(1.0) / 1.25).clamp(0.2, 6.0),
                                                    );
                                                }
                                                cx.notify();
                                            }))
                                            .child("−"),
                                    )
                                    .child(
                                        div()
                                            .id("img-zoom-fit")
                                            .h(px(24.0))
                                            .px(px(7.0))
                                            .rounded(px(6.0))
                                            .bg(rgb(t.sidebar_active))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .cursor_pointer()
                                            .text_size(px(11.0))
                                            .text_color(rgb(t.text))
                                            .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                if let Some(ref mut st) = this.image_preview {
                                                    st.zoom = if st.zoom.is_none() { Some(1.0) } else { None };
                                                }
                                                cx.notify();
                                            }))
                                            .child(zoom_label),
                                    )
                                    .child(
                                        div()
                                            .id("img-zoom-in")
                                            .w(px(24.0))
                                            .h(px(24.0))
                                            .rounded(px(6.0))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .cursor_pointer()
                                            .text_size(px(13.0))
                                            .text_color(rgb(t.text_dim))
                                            .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                if let Some(ref mut st) = this.image_preview {
                                                    st.zoom = Some(
                                                        (st.zoom.unwrap_or(1.0) * 1.25).clamp(0.2, 6.0),
                                                    );
                                                }
                                                cx.notify();
                                            }))
                                            .child("+"),
                                    )
                                    .child(
                                        div()
                                            .id("img-copy-path")
                                            .h(px(24.0))
                                            .px(px(8.0))
                                            .rounded(px(6.0))
                                            .border_1()
                                            .border_color(rgb(t.border_subtle))
                                            .flex()
                                            .items_center()
                                            .cursor_pointer()
                                            .text_size(px(11.0))
                                            .text_color(rgb(t.text_dim))
                                            .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                            .on_click(cx.listener(move |_, _, _, cx| {
                                                cx.write_to_clipboard(ClipboardItem::new_string(
                                                    source_for_copy.clone(),
                                                ));
                                            }))
                                            .child(lang.pick("Copy Path", "复制路径")),
                                    )
                                    .when_some(open_url, |row, url| {
                                        row.child(
                                            div()
                                                .id("img-open-browser")
                                                .h(px(24.0))
                                                .px(px(8.0))
                                                .rounded(px(6.0))
                                                .border_1()
                                                .border_color(rgb(t.border_subtle))
                                                .flex()
                                                .items_center()
                                                .cursor_pointer()
                                                .text_size(px(11.0))
                                                .text_color(rgb(t.text_dim))
                                                .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                                .on_click(cx.listener(move |_, _, _, cx| {
                                                    cx.open_url(&url);
                                                }))
                                                .child(lang.pick("Browser", "浏览器打开")),
                                        )
                                    })
                                    .child(
                                        div()
                                            .id("img-preview-close")
                                            .w(px(26.0))
                                            .h(px(26.0))
                                            .rounded(px(7.0))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .cursor_pointer()
                                            .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.image_preview = None;
                                                cx.notify();
                                            }))
                                            .child(icon_close(t.text_dim, 13.0)),
                                    ),
                            ),
                    )
                    // Image viewport
                    .child(
                        div()
                            .flex_1()
                            .min_h(px(0.0))
                            .w_full()
                            .p(px(16.0))
                            .bg(rgb(t.pane_bg))
                            .child(body),
                    )
                    // Subtle footer showing full resolved path
                    .child(
                        div()
                            .h(px(28.0))
                            .px(px(14.0))
                            .border_t_1()
                            .border_color(rgb(t.border_subtle))
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(12.0))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .text_size(px(10.5))
                                    .text_color(rgb(t.text_faint))
                                    .truncate()
                                    .child(source_label),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_size(px(10.5))
                                    .text_color(rgb(t.text_faint))
                                    .child(lang.pick(
                                        "+/- Zoom · 0 Fit · Esc Close",
                                        "+/- 缩放 · 0 适应 · Esc 关闭",
                                    )),
                            ),
                    ),
            )
            .into_any_element()
    }
}
