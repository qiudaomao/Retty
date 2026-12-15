use super::*;

impl WorkspaceView {
    // ---- Top-Left Eye Popover & Pinned Sidebar: Complete Pane & Agent Activity ----

    pub(super) fn collect_activity_sections(
        &self,
        query: &str,
        lang: Lang,
    ) -> (Vec<(&'static str, u32, Vec<ActivityItem>)>, usize, usize) {
        let t = self.theme;
        let mut tier_waiting: Vec<ActivityItem> = Vec::new();
        let mut tier_working: Vec<ActivityItem> = Vec::new();
        let mut tier_done: Vec<ActivityItem> = Vec::new();
        let mut tier_idle: Vec<ActivityItem> = Vec::new();

        for h in self.snapshots.iter() {
            if h.status != ConnStatus::Online {
                continue;
            }
            for s in &h.sessions {
                let s_label = if s.label.trim().is_empty() {
                    "Default".to_string()
                } else {
                    s.label.clone()
                };
                let Some(v) = h.views.get(&s.session_id) else {
                    continue;
                };
                for w in &v.windows {
                    let rep_meta =
                        representative_block(w, &h.blocks).and_then(|id| h.blocks.get(&id));
                    let tab_label = window_title(w, rep_meta);
                    for b in w.terminal_blocks() {
                        let m = h.blocks.get(&b.block_id);
                        let any_st = m.and_then(|meta| meta.primary_status());
                        let prog = program_name(m);
                        let running_shell = any_st.is_none() && is_running_shell_command(m, &prog);
                        let state_str = any_st
                            .map(|st| st.state.as_str())
                            .unwrap_or(if running_shell { "running" } else { "terminal" });

                        let (priority, reason) = match (state_str, any_st.and_then(|s| s.kind.as_deref())) {
                            ("blocked", Some("permission")) => (6u8, lang.pick("Waiting for permission", "等待授权")),
                            ("blocked", Some("question")) => (6u8, lang.pick("Waiting for answer", "等待回答")),
                            ("blocked", Some("auth")) => (6u8, lang.pick("Waiting for auth", "等待认证")),
                            ("blocked", _) => (6u8, lang.pick("Waiting for you", "等待处理")),
                            ("error", _) => (5u8, lang.pick("Failed", "失败")),
                            ("working", _) => (4u8, lang.pick("Working", "运行中")),
                            ("running", _) => (3u8, lang.pick("Running", "运行中")),
                            ("done", _) => (2u8, lang.pick("Done", "已完成")),
                            ("idle", _) => (2u8, lang.pick("Idle", "空闲")),
                            _ => (0u8, ""),
                        };

                        let detail = match any_st
                            .and_then(|st| st.msg.as_deref())
                            .filter(|msg| !msg.trim().is_empty())
                        {
                            Some(msg) if !reason.is_empty() => format!("{reason} · {msg}"),
                            Some(msg) => msg.to_string(),
                            None if running_shell && !prog.is_empty() => {
                                format!("{reason} · {}", display_program(m))
                            }
                            None => reason.to_string(),
                        };

                        let last_activity_ms = m.map(|meta| meta.status_updated_ms()).unwrap_or(0);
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
                            program: prog,
                            state: state_str.to_string(),
                            status_priority: priority,
                            last_activity_ms,
                        };

                        match priority {
                            5..=6 => tier_waiting.push(item),
                            3..=4 => tier_working.push(item),
                            2 => tier_done.push(item),
                            _ => tier_idle.push(item),
                        }
                    }
                }
            }
        }

        let query_tokens: Vec<String> = query
            .split_whitespace()
            .map(|tok| tok.to_ascii_lowercase())
            .filter(|tok| !tok.is_empty())
            .collect();
        if !query_tokens.is_empty() {
            let matches_query = |item: &ActivityItem| -> bool {
                let status_aliases = match item.state.as_str() {
                    "blocked" => "blocked waiting permission 等待",
                    "error" => "error failed 错误 失败",
                    "working" => "working running active agent 运行中 工作中",
                    "running" => "working running active shell command 运行中 工作中 终端",
                    "done" => "done finished 已完成 完成",
                    "idle" => "idle 空闲",
                    _ => "terminal shell 终端",
                };
                let hay = format!(
                    "{} {} {} {} {} {} {} {}",
                    item.program,
                    item.title,
                    item.detail,
                    item.host_label,
                    item.session_label,
                    item.tab_label,
                    item.state,
                    status_aliases
                )
                .to_ascii_lowercase();
                query_tokens.iter().all(|tok| hay.contains(tok.as_str()))
            };
            tier_waiting.retain(&matches_query);
            tier_working.retain(&matches_query);
            tier_done.retain(&matches_query);
            tier_idle.retain(&matches_query);
        }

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

        let sections: Vec<(&'static str, u32, Vec<ActivityItem>)> = [
            (lang.pick("WAITING FOR YOU", "等待处理"), t.blocked, tier_waiting),
            (lang.pick("WORKING", "运行中"), t.working, tier_working),
            (lang.pick("DONE", "已完成"), t.online, tier_done),
            (lang.pick("IDLE & TERMINALS", "空闲与终端"), t.text_faint, tier_idle),
        ]
        .into_iter()
        .filter(|(_, _, items)| !items.is_empty())
        .collect();

        (sections, waiting_count, total_count)
    }

    pub(super) fn collect_git_groups(&self, query: &str) -> (Vec<GitRepoGroup>, usize, usize) {
        let active_wt_key: Option<(String, String)> =
            self.selected_host_id.as_deref().and_then(|hid| {
                let bid = self.focused_block_id.as_deref()?;
                let h = self.snapshots.iter().find(|h| h.config.id == hid)?;
                let pwd = h.blocks.get(bid)?.pwd.as_deref()?;
                let (_, wt) = h.worktree_for_cwd(pwd)?;
                Some((hid.to_string(), crate::git::normalize_path_key(&wt.path)))
            });

        let query_tokens: Vec<String> = query
            .split_whitespace()
            .map(|s| s.to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .collect();
        let has_query = !query_tokens.is_empty();

        let mut groups: Vec<GitRepoGroup> = Vec::new();
        for h in self.snapshots.iter() {
            if h.status != ConnStatus::Online || h.git_repos.is_empty() {
                continue;
            }
            let mut repos: Vec<&crate::git::GitRepoWorktrees> = h.git_repos.values().collect();
            repos.sort_by(|a, b| {
                a.repo_name
                    .to_ascii_lowercase()
                    .cmp(&b.repo_name.to_ascii_lowercase())
            });

            for repo in repos {
                let repo_key = crate::git::normalize_path_key(&repo.repo_root);
                let mut repo_session_id: Option<String> = None;
                for s in &h.sessions {
                    if h.session_git_repos(&s.session_id)
                        .iter()
                        .any(|r| crate::git::normalize_path_key(&r.repo_root) == repo_key)
                    {
                        repo_session_id = Some(s.session_id.clone());
                        break;
                    }
                }
                let fallback_sid = repo_session_id
                    .clone()
                    .or_else(|| h.sessions.first().map(|s| s.session_id.clone()));

                let mut wt_items: Vec<GitWorktreeRow> = Vec::new();
                for wt in &repo.worktrees {
                    let wt_norm = crate::git::normalize_path_key(&wt.path);
                    let mut matched_sid = fallback_sid.clone().unwrap_or_default();
                    let mut matched_slabel = String::new();
                    let mut matched_wid: Option<String> = None;
                    let mut tab_count = 0usize;

                    for s in &h.sessions {
                        let wins = h.session_tabs_in_worktree(&s.session_id, &wt.path);
                        if !wins.is_empty() {
                            if matched_wid.is_none() {
                                matched_sid = s.session_id.clone();
                                matched_slabel = if s.label.trim().is_empty() {
                                    "Default".to_string()
                                } else {
                                    s.label.clone()
                                };
                                matched_wid = wins.first().cloned();
                            }
                            tab_count += wins.len();
                        }
                    }

                    if has_query {
                        let hay = format!(
                            "{} {} {} {} {} {}",
                            h.config.label,
                            repo.repo_name,
                            wt.dir_name,
                            wt.branch,
                            wt.path,
                            matched_slabel
                        )
                        .to_ascii_lowercase();
                        if !query_tokens.iter().all(|tok| hay.contains(tok.as_str())) {
                            continue;
                        }
                    }

                    let is_active = active_wt_key
                        .as_ref()
                        .is_some_and(|(ah, ap)| ah == &h.config.id && ap == &wt_norm);
                    wt_items.push(GitWorktreeRow {
                        path: wt.path.clone(),
                        dir_name: wt.dir_name.clone(),
                        branch: wt.branch.clone(),
                        is_main: wt.is_main,
                        is_active,
                        session_id: matched_sid,
                        session_label: matched_slabel,
                        tab_window_id: matched_wid,
                        tab_count,
                    });
                }

                if !wt_items.is_empty() {
                    groups.push(GitRepoGroup {
                        host_id: h.config.id.clone(),
                        host_label: h.config.label.clone(),
                        default_session_id: fallback_sid,
                        repo_root: repo.repo_root.clone(),
                        repo_name: repo.repo_name.clone(),
                        worktrees: wt_items,
                    });
                }
            }
        }

        let repo_count = groups.len();
        let wt_count: usize = groups.iter().map(|g| g.worktrees.len()).sum();
        (groups, repo_count, wt_count)
    }

    pub(super) fn render_pinned_waiting_sidebar(
        &self,
        filter_query: &str,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let t = self.theme;
        let lang = self.lang();
        let zh = lang == Lang::Zh;
        let now_ms = now_epoch_ms();
        let has_query = !filter_query.trim().is_empty();
        let (sections, waiting_count, total_count) = self.collect_activity_sections(filter_query, lang);

        div()
            .flex_1()
            .min_h(px(0.0))
            .flex()
            .flex_col()
            .overflow_hidden()
            // Compact pinned header with unpin toggle
            .child(
                div()
                    .pl(px(12.0))
                    .pr(px(4.0))
                    .pt(px(2.0))
                    .pb(px(6.0))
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
                            .gap(px(6.0))
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(t.text))
                                    .truncate()
                                    .child(lang.pick("Activity", "全部状态")),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .px(px(5.0))
                                    .py(px(0.5))
                                    .rounded(px(99.0))
                                    .bg(rgb(t.sidebar_hover))
                                    .text_size(px(9.5))
                                    .text_color(rgb(if waiting_count > 0 { t.blocked } else { t.text_faint }))
                                    .child(if waiting_count > 0 {
                                        format!("{waiting_count}/{total_count}")
                                    } else {
                                        format!("{total_count}")
                                    }),
                            ),
                    )
                    .child(
                        div()
                            .id("pinned-waiting-unpin")
                            .flex_shrink_0()
                            .w(px(22.0))
                            .h(px(22.0))
                            .rounded(px(6.0))
                            .bg(rgba(t.accent_soft))
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .hover(move |s| s.bg(rgba((t.accent << 8) | if t.dark { 0x42 } else { 0x2E })))
                            .tooltip(hover_tooltip(
                                lang.pick("Unpin (back to Sessions)", "取消固定（返回会话列表）"),
                                None,
                                t,
                            ))
                            .on_click(cx.listener(|this, _, _, cx| this.unpin_sidebar_panel(cx)))
                            .child(icon_pin(t.accent, 11.5)),
                    ),
            )
            .child(
                div()
                    .id("sidebar-pinned-waiting-scroll")
                    .flex_1()
                    .min_w(px(0.0))
                    .overflow_y_scroll()
                    .overflow_x_hidden()
                    .pl(px(8.0))
                    .pr(px(2.0))
                    .pb(px(4.0))
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .when(sections.is_empty(), |el| {
                        el.child(
                            div()
                                .py(px(24.0))
                                .px(px(10.0))
                                .flex()
                                .flex_col()
                                .items_center()
                                .gap(px(3.0))
                                .child(
                                    div()
                                        .text_size(px(12.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(rgb(t.text_dim))
                                        .child(if has_query {
                                            lang.pick("No matching panes", "没有匹配的窗格")
                                        } else {
                                            lang.pick("No active panes", "暂无活跃窗格")
                                        }),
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
                            .gap(px(1.5))
                            .when(sec_idx > 0, |el| {
                                el.mt(px(5.0))
                                    .pt(px(6.0))
                                    .border_t_1()
                                    .border_color(rgb(t.border_subtle))
                            })
                            .child(
                                div()
                                    .px(px(6.0))
                                    .py(px(2.0))
                                    .text_size(px(9.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(color))
                                    .child(format!("{title} ({count})")),
                            )
                            .children(items.into_iter().map(|item| {
                                let hid = item.host_id;
                                let sid = item.session_id;
                                let wid = item.window_id;
                                let bid = item.block_id;
                                let is_focused = self.selected_host_id.as_deref() == Some(hid.as_str())
                                    && self.focused_block_id.as_deref() == Some(bid.as_str());
                                let dot_color = match item.state.as_str() {
                                    "blocked" => t.blocked,
                                    "error" => t.error,
                                    "working" | "running" => t.working,
                                    "done" => t.online,
                                    "idle" => t.text_dim,
                                    _ => t.text_faint,
                                };
                                let rel_time = format_relative_time(item.last_activity_ms, now_ms, zh);
                                let sub = if !item.detail.is_empty() {
                                    format!("{} · {}", item.host_label, item.detail)
                                } else {
                                    format!("{} · {}", item.host_label, item.session_label)
                                };
                                let sub_color = if matches!(
                                    item.state.as_str(),
                                    "blocked" | "error" | "working" | "running"
                                ) {
                                    dot_color
                                } else {
                                    t.text_faint
                                };
                                div()
                                    .id(SharedString::from(format!("pin-wait-{hid}-{bid}")))
                                    .w_full()
                                    .min_w(px(0.0))
                                    .px(px(7.0))
                                    .py(px(5.5))
                                    .rounded(px(8.0))
                                    .when(is_focused, |el| {
                                        el.bg(rgb(if t.dark { t.sidebar_active } else { t.tab_active_bg }))
                                    })
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                    .flex()
                                    .items_center()
                                    .gap(px(7.0))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.focus_pane(
                                            hid.clone(),
                                            sid.clone(),
                                            wid.clone(),
                                            bid.clone(),
                                            cx,
                                        );
                                    }))
                                    .child(program_badge(&item.program, &t))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w(px(0.0))
                                            .overflow_hidden()
                                            .flex()
                                            .flex_col()
                                            .gap(px(1.0))
                                            .child(
                                                div()
                                                    .text_size(px(11.5))
                                                    .font_weight(if is_focused {
                                                        FontWeight::SEMIBOLD
                                                    } else {
                                                        FontWeight::MEDIUM
                                                    })
                                                    .text_color(rgb(t.text))
                                                    .truncate()
                                                    .child(item.title),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(10.0))
                                                    .text_color(rgb(sub_color))
                                                    .truncate()
                                                    .child(sub),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .flex_shrink_0()
                                            .flex()
                                            .flex_col()
                                            .items_end()
                                            .gap(px(2.0))
                                            .child(
                                                div()
                                                    .w(px(6.0))
                                                    .h(px(6.0))
                                                    .rounded(px(99.0))
                                                    .bg(rgb(dot_color)),
                                            )
                                            .when(!rel_time.is_empty(), |el| {
                                                el.child(
                                                    div()
                                                        .text_size(px(9.0))
                                                        .text_color(rgb(t.text_faint))
                                                        .child(rel_time),
                                                )
                                            }),
                                    )
                            }))
                    })),
            )
    }

    pub(super) fn render_pinned_git_sidebar(
        &self,
        filter_query: &str,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let t = self.theme;
        let lang = self.lang();
        let has_query = !filter_query.trim().is_empty();
        let (groups, repo_count, _wt_count) = self.collect_git_groups(filter_query);

        div()
            .flex_1()
            .min_h(px(0.0))
            .flex()
            .flex_col()
            .overflow_hidden()
            // Compact pinned header with unpin toggle
            .child(
                div()
                    .pl(px(12.0))
                    .pr(px(4.0))
                    .pt(px(2.0))
                    .pb(px(6.0))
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
                            .gap(px(6.0))
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(t.text))
                                    .truncate()
                                    .child(lang.pick("Git Projects", "Git 工程")),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .px(px(5.0))
                                    .py(px(0.5))
                                    .rounded(px(99.0))
                                    .bg(rgb(t.sidebar_hover))
                                    .text_size(px(9.5))
                                    .text_color(rgb(t.text_faint))
                                    .child(format!("{repo_count}")),
                            ),
                    )
                    .child(
                        div()
                            .id("pinned-git-unpin")
                            .flex_shrink_0()
                            .w(px(22.0))
                            .h(px(22.0))
                            .rounded(px(6.0))
                            .bg(rgba(t.accent_soft))
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .hover(move |s| s.bg(rgba((t.accent << 8) | if t.dark { 0x42 } else { 0x2E })))
                            .tooltip(hover_tooltip(
                                lang.pick("Unpin (back to Sessions)", "取消固定（返回会话列表）"),
                                None,
                                t,
                            ))
                            .on_click(cx.listener(|this, _, _, cx| this.unpin_sidebar_panel(cx)))
                            .child(icon_pin(t.accent, 11.5)),
                    ),
            )
            .child(
                div()
                    .id("sidebar-pinned-git-scroll")
                    .flex_1()
                    .min_w(px(0.0))
                    .overflow_y_scroll()
                    .overflow_x_hidden()
                    .pl(px(8.0))
                    .pr(px(2.0))
                    .pb(px(4.0))
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .when(groups.is_empty(), |el| {
                        el.child(
                            div()
                                .py(px(24.0))
                                .px(px(10.0))
                                .flex()
                                .flex_col()
                                .items_center()
                                .gap(px(3.0))
                                .child(
                                    div()
                                        .text_size(px(12.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(rgb(t.text_dim))
                                        .child(if has_query {
                                            lang.pick("No matching repos", "没有匹配的 Git 工程")
                                        } else {
                                            lang.pick("No Git repos detected", "暂未检测到 Git 工程")
                                        }),
                                ),
                        )
                    })
                    .children(groups.into_iter().enumerate().map(|(g_idx, group)| {
                        let hid_new = group.host_id.clone();
                        let sid_new = group.default_session_id.clone();
                        let root_new = group.repo_root.clone();
                        let name_new = group.repo_name.clone();
                        let hid_ref = group.host_id.clone();
                        let root_ref = group.repo_root.clone();
                        let repo_group_id = SharedString::from(format!("pin-git-repo-{g_idx}"));
                        div()
                            .w_full()
                            .flex()
                            .flex_col()
                            .gap(px(1.5))
                            .when(g_idx > 0, |el| {
                                el.mt(px(3.0))
                                    .pt(px(6.0))
                                    .border_t_1()
                                    .border_color(rgb(t.border_subtle))
                            })
                            .child(
                                div()
                                    .group(repo_group_id.clone())
                                    .px(px(6.0))
                                    .py(px(2.0))
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(4.0))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w(px(0.0))
                                            .flex()
                                            .items_center()
                                            .gap(px(5.0))
                                            .child(
                                                div()
                                                    .text_size(px(11.5))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(rgb(t.text))
                                                    .truncate()
                                                    .child(group.repo_name.clone()),
                                            )
                                            .child(
                                                div()
                                                    .flex_shrink_0()
                                                    .px(px(4.0))
                                                    .py(px(0.5))
                                                    .rounded(px(4.0))
                                                    .bg(rgb(t.sidebar_hover))
                                                    .text_size(px(9.0))
                                                    .text_color(rgb(t.text_faint))
                                                    .child(group.host_label.clone()),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .flex_shrink_0()
                                            .flex()
                                            .items_center()
                                            .gap(px(1.0))
                                            .child(
                                                div()
                                                    .id(SharedString::from(format!("pin-git-ref-{g_idx}")))
                                                    .w(px(20.0))
                                                    .h(px(20.0))
                                                    .rounded(px(5.0))
                                                    .flex()
                                                    .items_center()
                                                    .justify_center()
                                                    .cursor_pointer()
                                                    .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                                    .tooltip(hover_tooltip(
                                                        lang.pick("Refresh Worktrees", "刷新 Worktree"),
                                                        None,
                                                        t,
                                                    ))
                                                    .on_click(cx.listener(move |this, _, _, _| {
                                                        this.backend.send(HostCommand::RefreshWorktrees {
                                                            host_id: hid_ref.clone(),
                                                            cwd: root_ref.clone(),
                                                        });
                                                    }))
                                                    .child(icon_refresh(t.text_dim, 10.5)),
                                            )
                                            .when_some(sid_new, |el, sid_for_new| {
                                                el.child(
                                                    div()
                                                        .id(SharedString::from(format!("pin-git-add-{g_idx}")))
                                                        .w(px(20.0))
                                                        .h(px(20.0))
                                                        .rounded(px(5.0))
                                                        .flex()
                                                        .items_center()
                                                        .justify_center()
                                                        .cursor_pointer()
                                                        .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                                        .tooltip(hover_tooltip(
                                                            lang.pick("New Worktree…", "新建 Worktree…"),
                                                            None,
                                                            t,
                                                        ))
                                                        .on_click(cx.listener(move |this, _, window, cx| {
                                                            this.open_create_worktree_modal(
                                                                hid_new.clone(),
                                                                sid_for_new.clone(),
                                                                root_new.clone(),
                                                                name_new.clone(),
                                                                window,
                                                                cx,
                                                            );
                                                        }))
                                                        .child(icon_plus(t.text_dim, 11.0)),
                                                )
                                            }),
                                    ),
                            )
                            .children(group.worktrees.into_iter().enumerate().map(|(w_idx, wt)| {
                                let hid_click = group.host_id.clone();
                                let sid_click = wt.session_id.clone();
                                let wid_click = wt.tab_window_id.clone();
                                let path_click = wt.path.clone();
                                let hid_del = group.host_id.clone();
                                let sid_del = wt.session_id.clone();
                                let root_del = group.repo_root.clone();
                                let path_del = wt.path.clone();
                                let dir_del = wt.dir_name.clone();
                                let branch_del = wt.branch.clone();
                                let tab_count = wt.tab_count;
                                let wt_group = SharedString::from(format!("pin-wt-{g_idx}-{w_idx}"));
                                let pill_bg: Hsla = if wt.is_active || !wt.is_main {
                                    rgba((t.accent << 8) | if t.dark { 0x26 } else { 0x1A }).into()
                                } else {
                                    rgb(t.sidebar_hover).into()
                                };
                                let pill_fg = if wt.is_active || !wt.is_main {
                                    t.accent
                                } else {
                                    t.text_dim
                                };
                                let subtitle = if !wt.session_label.is_empty() && tab_count > 0 {
                                    format!("{} · {tab_count}", wt.session_label)
                                } else {
                                    pretty_path(Some(&wt.path)).unwrap_or(wt.path.clone())
                                };
                                div()
                                    .id(SharedString::from(format!("pin-git-wt-{g_idx}-{w_idx}")))
                                    .group(wt_group.clone())
                                    .w_full()
                                    .min_w(px(0.0))
                                    .px(px(7.0))
                                    .py(px(5.0))
                                    .rounded(px(8.0))
                                    .when(wt.is_active, |el| {
                                        el.bg(rgba((t.accent << 8) | if t.dark { 0x1A } else { 0x12 }))
                                    })
                                    .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                    .cursor_pointer()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.0))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if sid_click.is_empty() {
                                            return;
                                        }
                                        this.select_session(hid_click.clone(), sid_click.clone(), cx);
                                        if let Some(ref wid) = wid_click {
                                            this.select_window(wid.clone(), cx);
                                        } else {
                                            this.pending_focus_new_window =
                                                Some((hid_click.clone(), sid_click.clone()));
                                            let shell = this.default_shell_for_host(&hid_click);
                                            this.backend.send(HostCommand::NewWindowAtCwd {
                                                host_id: hid_click.clone(),
                                                session_id: sid_click.clone(),
                                                cwd: path_click.clone(),
                                                shell,
                                            });
                                        }
                                        cx.notify();
                                    }))
                                    .child(icon_git_branch(pill_fg, 11.5))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w(px(0.0))
                                            .flex()
                                            .flex_col()
                                            .gap(px(1.5))
                                            .child(
                                                div()
                                                    .flex()
                                                    .items_center()
                                                    .gap(px(4.0))
                                                    .child(
                                                        div()
                                                            .flex_1()
                                                            .min_w(px(0.0))
                                                            .text_size(px(11.5))
                                                            .font_weight(if wt.is_active {
                                                                FontWeight::SEMIBOLD
                                                            } else {
                                                                FontWeight::MEDIUM
                                                            })
                                                            .text_color(rgb(t.text))
                                                            .truncate()
                                                            .child(wt.dir_name),
                                                    )
                                                    .child(
                                                        div()
                                                            .flex_shrink_0()
                                                            .max_w(px(92.0))
                                                            .px(px(4.5))
                                                            .py(px(0.5))
                                                            .rounded(px(4.0))
                                                            .bg(pill_bg)
                                                            .text_size(px(9.5))
                                                            .text_color(rgb(pill_fg))
                                                            .truncate()
                                                            .child(wt.branch),
                                                    ),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(10.0))
                                                    .text_color(rgb(t.text_faint))
                                                    .truncate()
                                                    .child(subtitle),
                                            ),
                                    )
                                    .when(!wt.is_main && !sid_del.is_empty(), |el| {
                                        el.child(
                                            div()
                                                .id(SharedString::from(format!("pin-git-del-{g_idx}-{w_idx}")))
                                                .flex_shrink_0()
                                                .w(px(18.0))
                                                .h(px(18.0))
                                                .rounded(px(5.0))
                                                .opacity(0.0)
                                                .group_hover(wt_group.clone(), |s| s.opacity(1.0))
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .cursor_pointer()
                                                .hover(move |s| s.bg(rgba((t.error << 8) | 0x24)))
                                                .tooltip(hover_tooltip(
                                                    lang.pick("Delete Worktree…", "删除 Worktree…"),
                                                    None,
                                                    t,
                                                ))
                                                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                                    cx.stop_propagation();
                                                })
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    this.open_delete_worktree_modal(
                                                        hid_del.clone(),
                                                        sid_del.clone(),
                                                        root_del.clone(),
                                                        path_del.clone(),
                                                        dir_del.clone(),
                                                        branch_del.clone(),
                                                        tab_count,
                                                        cx,
                                                    );
                                                }))
                                                .child(icon_close(t.text_faint, 10.0)),
                                        )
                                    })
                            }))
                    })),
            )
    }

    pub(super) fn render_waiting_popover(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.theme;
        let lang = self.lang();
        let zh = lang == Lang::Zh;
        let now_ms = now_epoch_ms();
        let has_query = !self.waiting_query.trim().is_empty();
        let (sections, waiting_count, total_count) =
            self.collect_activity_sections(&self.waiting_query, lang);

        let render_row = |item: ActivityItem, t: Theme, cx: &mut Context<Self>| {
            let hid = item.host_id;
            let sid = item.session_id;
            let wid = item.window_id;
            let bid = item.block_id;
            let dot_color = match item.state.as_str() {
                "blocked" => t.blocked,
                "error" => t.error,
                "working" | "running" => t.working,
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

        div()
            .id("waiting-backdrop")
            .occlude()
            .absolute()
            .inset_0()
            .on_scroll(|_, _, cx| cx.stop_propagation())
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
                                    .flex()
                                    .items_center()
                                    .gap(px(8.0))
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
                                    )
                                    .child(
                                        div()
                                            .id("waiting-pin-btn")
                                            .w(px(24.0))
                                            .h(px(24.0))
                                            .rounded(px(6.0))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .cursor_pointer()
                                            .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                            .tooltip(hover_tooltip(
                                                lang.pick("Pin to Sidebar", "固定到侧边栏"),
                                                None,
                                                t,
                                            ))
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                let q = this.waiting_query.clone();
                                                this.pin_sidebar_panel(PinnedSidebarPanel::Waiting, q, cx);
                                            }))
                                            .child(icon_pin(t.text_dim, 13.0)),
                                    ),
                            ),
                    )
                    // Keyword filter input bar to quickly find agents/sessions/hosts
                    .child(
                        div()
                            .px(px(12.0))
                            .py(px(8.0))
                            .border_b_1()
                            .border_color(rgb(t.border_subtle))
                            .child(
                                div()
                                    .h(px(30.0))
                                    .px(px(9.0))
                                    .rounded(px(8.0))
                                    .bg(rgb(t.pane_bg))
                                    .border_1()
                                    .border_color(rgb(if has_query { t.accent } else { t.border_subtle }))
                                    .flex()
                                    .items_center()
                                    .gap(px(7.0))
                                    .child(icon_search(t.text_dim, 12.5))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w(px(0.0))
                                            .overflow_hidden()
                                            .text_size(px(12.0))
                                            .text_color(rgb(if self.waiting_query.is_empty() { t.text_faint } else { t.text }))
                                            .truncate()
                                            .child(if self.waiting_query.is_empty() {
                                                lang.pick(
                                                    "Filter agents, sessions, hosts, status…",
                                                    "输入关键字过滤 Agent、会话、主机、状态…",
                                                )
                                                .to_string()
                                            } else {
                                                format!("{}▎", self.waiting_query)
                                            }),
                                    )
                                    .when(!self.waiting_query.is_empty(), |el| {
                                        el.child(
                                            div()
                                                .id("waiting-query-clear")
                                                .w(px(18.0))
                                                .h(px(18.0))
                                                .rounded(px(999.0))
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .cursor_pointer()
                                                .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.waiting_query.clear();
                                                    cx.notify();
                                                }))
                                                .child(icon_close(t.text_dim, 10.5)),
                                        )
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
                                                .child(if has_query {
                                                    lang.pick("No matching agents or panes", "没有匹配的 Agent 或窗格")
                                                } else {
                                                    lang.pick("No active panes", "当前没有活跃窗格")
                                                }),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(11.5))
                                                .text_color(rgb(t.text_faint))
                                                .child(if has_query {
                                                    lang.pick("Try another keyword or press Esc to clear.", "试试其他关键字，或按 Esc 清空搜索")
                                                } else {
                                                    lang.pick("All agents and terminals across online hosts appear here.", "所有在线主机的 Agent 与终端窗格都会按状态与最近时间显示在此处")
                                                }),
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

    pub(super) fn render_git_popover(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.theme;
        let lang = self.lang();
        let zh = lang == Lang::Zh;
        let has_query = !self.git_popover_query.trim().is_empty();
        let (groups, repo_count, wt_count) = self.collect_git_groups(&self.git_popover_query);

        div()
            .id("git-popover-backdrop")
            .occlude()
            .absolute()
            .inset_0()
            .on_scroll(|_, _, cx| cx.stop_propagation())
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.git_popover_open = false;
                    cx.notify();
                }),
            )
            .child(
                div()
                    .absolute()
                    .top(px(44.0))
                    .left(px(14.0))
                    .w(px(410.0))
                    .max_h(px(540.0))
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
                                    .flex()
                                    .items_center()
                                    .gap(px(7.0))
                                    .child(icon_git_branch(t.accent, 14.0))
                                    .child(
                                        div()
                                            .text_size(px(13.0))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(t.text))
                                            .child(lang.pick("Git Projects & Branches", "Git 工程与分支")),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(8.0))
                                    .child(
                                        div()
                                            .text_size(px(11.0))
                                            .text_color(rgb(t.text_faint))
                                            .child(if repo_count > 0 {
                                                if zh {
                                                    format!("{repo_count} 个工程 · {wt_count} 个 Worktree")
                                                } else {
                                                    format!("{repo_count} repos · {wt_count} worktrees")
                                                }
                                            } else {
                                                lang.pick("None detected", "暂无工程").to_string()
                                            }),
                                    )
                                    .child(
                                        div()
                                            .id("git-pin-btn")
                                            .w(px(24.0))
                                            .h(px(24.0))
                                            .rounded(px(6.0))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .cursor_pointer()
                                            .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                            .tooltip(hover_tooltip(
                                                lang.pick("Pin to Sidebar", "固定到侧边栏"),
                                                None,
                                                t,
                                            ))
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                let q = this.git_popover_query.clone();
                                                this.pin_sidebar_panel(PinnedSidebarPanel::Git, q, cx);
                                            }))
                                            .child(icon_pin(t.text_dim, 13.0)),
                                    ),
                            ),
                    )
                    // Keyword filter bar
                    .child(
                        div()
                            .px(px(12.0))
                            .py(px(8.0))
                            .border_b_1()
                            .border_color(rgb(t.border_subtle))
                            .child(
                                div()
                                    .h(px(30.0))
                                    .px(px(9.0))
                                    .rounded(px(8.0))
                                    .bg(rgb(t.pane_bg))
                                    .border_1()
                                    .border_color(rgb(if has_query { t.accent } else { t.border_subtle }))
                                    .flex()
                                    .items_center()
                                    .gap(px(7.0))
                                    .child(icon_search(t.text_dim, 12.5))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w(px(0.0))
                                            .overflow_hidden()
                                            .text_size(px(12.0))
                                            .text_color(rgb(if self.git_popover_query.is_empty() {
                                                t.text_faint
                                            } else {
                                                t.text
                                            }))
                                            .truncate()
                                            .child(if self.git_popover_query.is_empty() {
                                                lang.pick(
                                                    "Filter repos, branches, worktrees, hosts…",
                                                    "输入关键字过滤工程、分支、Worktree、主机…",
                                                )
                                                .to_string()
                                            } else {
                                                format!("{}▎", self.git_popover_query)
                                            }),
                                    )
                                    .when(!self.git_popover_query.is_empty(), |el| {
                                        el.child(
                                            div()
                                                .id("git-query-clear")
                                                .w(px(18.0))
                                                .h(px(18.0))
                                                .rounded(px(999.0))
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .cursor_pointer()
                                                .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.git_popover_query.clear();
                                                    cx.notify();
                                                }))
                                                .child(icon_close(t.text_dim, 10.0)),
                                        )
                                    }),
                            ),
                    )
                    // Scrollable repo & worktree list
                    .child(
                        div()
                            .id("git-popover-scroll")
                            .flex_1()
                            .max_h(px(430.0))
                            .overflow_y_scroll()
                            .p(px(8.0))
                            .flex()
                            .flex_col()
                            .gap(px(6.0))
                            .when(groups.is_empty(), |el| {
                                el.child(
                                    div()
                                        .py(px(28.0))
                                        .px(px(14.0))
                                        .flex()
                                        .flex_col()
                                        .items_center()
                                        .gap(px(4.0))
                                        .child(
                                            div()
                                                .text_size(px(13.0))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(rgb(t.text_dim))
                                                .child(if has_query {
                                                    lang.pick("No matching repositories", "没有匹配的 Git 工程或分支")
                                                } else {
                                                    lang.pick("No Git repositories detected", "暂未检测到 Git 工程")
                                                }),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(11.5))
                                                .text_color(rgb(t.text_faint))
                                                .child(if has_query {
                                                    lang.pick("Try another keyword or press Esc to clear.", "试试其他关键字，或按 Esc 清空搜索")
                                                } else {
                                                    lang.pick("Open a terminal inside any Git repository to see its branches here.", "在任意终端进入 Git 仓库目录后，这里会自动汇总显示所有工程与分支")
                                                }),
                                        ),
                                )
                            })
                            .children(groups.into_iter().enumerate().map(|(g_idx, group)| {
                                let hid_new = group.host_id.clone();
                                let sid_new = group.default_session_id.clone();
                                let root_new = group.repo_root.clone();
                                let name_new = group.repo_name.clone();
                                let hid_ref = group.host_id.clone();
                                let root_ref = group.repo_root.clone();
                                div()
                                    .w_full()
                                    .flex()
                                    .flex_col()
                                    .gap(px(2.0))
                                    .when(g_idx > 0, |el| {
                                        el.mt(px(4.0))
                                            .pt(px(8.0))
                                            .border_t_1()
                                            .border_color(rgb(t.border_subtle))
                                    })
                                    // Repo header row
                                    .child(
                                        div()
                                            .px(px(8.0))
                                            .py(px(3.0))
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
                                                    .gap(px(6.0))
                                                    .child(
                                                        div()
                                                            .text_size(px(12.0))
                                                            .font_weight(FontWeight::SEMIBOLD)
                                                            .text_color(rgb(t.text))
                                                            .truncate()
                                                            .child(group.repo_name.clone()),
                                                    )
                                                    .child(
                                                        div()
                                                            .flex_shrink_0()
                                                            .px(px(5.0))
                                                            .py(px(1.0))
                                                            .rounded(px(4.0))
                                                            .bg(rgb(t.sidebar_hover))
                                                            .text_size(px(10.0))
                                                            .text_color(rgb(t.text_faint))
                                                            .child(group.host_label.clone()),
                                                    ),
                                            )
                                            .child(
                                                div()
                                                    .flex_shrink_0()
                                                    .flex()
                                                    .items_center()
                                                    .gap(px(2.0))
                                                    .child(
                                                        div()
                                                            .id(SharedString::from(format!("git-pop-ref-{g_idx}")))
                                                            .w(px(22.0))
                                                            .h(px(22.0))
                                                            .rounded(px(6.0))
                                                            .flex()
                                                            .items_center()
                                                            .justify_center()
                                                            .cursor_pointer()
                                                            .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                                            .tooltip(hover_tooltip(
                                                                lang.pick("Refresh Worktrees", "刷新 Worktree"),
                                                                None,
                                                                t,
                                                            ))
                                                            .on_click(cx.listener(move |this, _, _, _| {
                                                                this.backend.send(HostCommand::RefreshWorktrees {
                                                                    host_id: hid_ref.clone(),
                                                                    cwd: root_ref.clone(),
                                                                });
                                                            }))
                                                            .child(icon_refresh(t.text_dim, 11.5)),
                                                    )
                                                    .when_some(sid_new, |el, sid_for_new| {
                                                        el.child(
                                                            div()
                                                                .id(SharedString::from(format!("git-pop-add-{g_idx}")))
                                                                .w(px(22.0))
                                                                .h(px(22.0))
                                                                .rounded(px(6.0))
                                                                .flex()
                                                                .items_center()
                                                                .justify_center()
                                                                .cursor_pointer()
                                                                .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                                                .tooltip(hover_tooltip(
                                                                    lang.pick("New Worktree…", "新建 Worktree…"),
                                                                    None,
                                                                    t,
                                                                ))
                                                                .on_click(cx.listener(move |this, _, window, cx| {
                                                                    this.git_popover_open = false;
                                                                    this.open_create_worktree_modal(
                                                                        hid_new.clone(),
                                                                        sid_for_new.clone(),
                                                                        root_new.clone(),
                                                                        name_new.clone(),
                                                                        window,
                                                                        cx,
                                                                    );
                                                                }))
                                                                .child(icon_plus(t.text_dim, 12.0)),
                                                        )
                                                    }),
                                            ),
                                    )
                                    // Worktree rows under this repo
                                    .children(group.worktrees.into_iter().enumerate().map(|(w_idx, wt)| {
                                        let hid_click = group.host_id.clone();
                                        let sid_click = wt.session_id.clone();
                                        let wid_click = wt.tab_window_id.clone();
                                        let path_click = wt.path.clone();
                                        let hid_del = group.host_id.clone();
                                        let sid_del = wt.session_id.clone();
                                        let root_del = group.repo_root.clone();
                                        let path_del = wt.path.clone();
                                        let dir_del = wt.dir_name.clone();
                                        let branch_del = wt.branch.clone();
                                        let tab_count = wt.tab_count;
                                        let pill_bg: Hsla = if wt.is_active || !wt.is_main {
                                            rgba((t.accent << 8) | if t.dark { 0x26 } else { 0x1A }).into()
                                        } else {
                                            rgb(t.sidebar_hover).into()
                                        };
                                        let pill_fg = if wt.is_active || !wt.is_main {
                                            t.accent
                                        } else {
                                            t.text_dim
                                        };
                                        div()
                                            .id(SharedString::from(format!("git-pop-wt-{g_idx}-{w_idx}")))
                                            .w_full()
                                            .px(px(10.0))
                                            .py(px(6.5))
                                            .rounded(px(8.0))
                                            .when(wt.is_active, |el| {
                                                el.bg(rgba((t.accent << 8) | if t.dark { 0x1A } else { 0x12 }))
                                            })
                                            .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                            .cursor_pointer()
                                            .flex()
                                            .items_center()
                                            .gap(px(8.0))
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.git_popover_open = false;
                                                if sid_click.is_empty() {
                                                    cx.notify();
                                                    return;
                                                }
                                                this.select_session(hid_click.clone(), sid_click.clone(), cx);
                                                if let Some(ref wid) = wid_click {
                                                    this.select_window(wid.clone(), cx);
                                                } else {
                                                    this.pending_focus_new_window =
                                                        Some((hid_click.clone(), sid_click.clone()));
                                                    let shell = this.default_shell_for_host(&hid_click);
                                                    this.backend.send(HostCommand::NewWindowAtCwd {
                                                        host_id: hid_click.clone(),
                                                        session_id: sid_click.clone(),
                                                        cwd: path_click.clone(),
                                                        shell,
                                                    });
                                                }
                                                cx.notify();
                                            }))
                                            .child(icon_git_branch(pill_fg, 12.5))
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w(px(0.0))
                                                    .flex()
                                                    .flex_col()
                                                    .gap(px(1.0))
                                                    .child(
                                                        div()
                                                            .flex()
                                                            .items_center()
                                                            .gap(px(6.0))
                                                            .child(
                                                                div()
                                                                    .text_size(px(12.0))
                                                                    .font_weight(if wt.is_active {
                                                                        FontWeight::SEMIBOLD
                                                                    } else {
                                                                        FontWeight::MEDIUM
                                                                    })
                                                                    .text_color(rgb(t.text))
                                                                    .truncate()
                                                                    .child(wt.dir_name),
                                                            )
                                                            .child(
                                                                div()
                                                                    .flex_shrink_0()
                                                                    .max_w(px(140.0))
                                                                    .px(px(5.5))
                                                                    .py(px(1.0))
                                                                    .rounded(px(4.0))
                                                                    .bg(pill_bg)
                                                                    .text_size(px(10.5))
                                                                    .text_color(rgb(pill_fg))
                                                                    .truncate()
                                                                    .child(wt.branch),
                                                            ),
                                                    )
                                                    .child(
                                                        div()
                                                            .text_size(px(10.5))
                                                            .text_color(rgb(t.text_faint))
                                                            .truncate()
                                                            .child(if !wt.session_label.is_empty() && tab_count > 0 {
                                                                format!(
                                                                    "{} · {} ({})",
                                                                    wt.session_label, wt.path, tab_count
                                                                )
                                                            } else {
                                                                wt.path
                                                            }),
                                                    ),
                                            )
                                            .when(!wt.is_main && !sid_del.is_empty(), |el| {
                                                el.child(
                                                    div()
                                                        .id(SharedString::from(format!("git-pop-del-{g_idx}-{w_idx}")))
                                                        .flex_shrink_0()
                                                        .w(px(22.0))
                                                        .h(px(22.0))
                                                        .rounded(px(6.0))
                                                        .flex()
                                                        .items_center()
                                                        .justify_center()
                                                        .cursor_pointer()
                                                        .hover(move |s| s.bg(rgba((t.error << 8) | 0x24)))
                                                        .tooltip(hover_tooltip(
                                                            lang.pick("Delete Worktree…", "删除 Worktree…"),
                                                            None,
                                                            t,
                                                        ))
                                                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                                            cx.stop_propagation();
                                                        })
                                                        .on_click(cx.listener(move |this, _, _, cx| {
                                                            cx.stop_propagation();
                                                            this.git_popover_open = false;
                                                            this.open_delete_worktree_modal(
                                                                hid_del.clone(),
                                                                sid_del.clone(),
                                                                root_del.clone(),
                                                                path_del.clone(),
                                                                dir_del.clone(),
                                                                branch_del.clone(),
                                                                tab_count,
                                                                cx,
                                                            );
                                                        }))
                                                        .child(icon_close(t.text_faint, 11.0)),
                                                )
                                            })
                                    }))
                            })),
                    )
                    .with_animation(
                        "git-pop-in",
                        Animation::new(Duration::from_millis(150)).with_easing(ease_out_quint()),
                        |el, d| el.mt(px(-6.0 * (1.0 - d))).opacity(d),
                    ),
            )
    }

    // ---- Pane Header Worktree Hover Dropdown (Compact List + Grouped Multi-Panes + Create) ----

    pub(super) fn render_pane_wt_hover_menu(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(ref st) = self.hovered_pane_wt_menu else {
            return div().into_any_element();
        };
        let Some(host) = self.snapshots.iter().find(|h| h.config.id == st.host_id) else {
            return div().into_any_element();
        };
        let repo_key = crate::git::normalize_path_key(&st.repo_root);
        let Some(repo) = host.git_repos.get(&repo_key) else {
            return div().into_any_element();
        };

        let t = self.theme;
        let lang = self.lang();
        let vp = window.viewport_size();
        let menu_w = 264.0f32;
        let x = (f32::from(st.anchor.x) - menu_w)
            .min((f32::from(vp.width) - menu_w - 10.0).max(10.0))
            .max(10.0);
        let y = f32::from(st.anchor.y).max(8.0);
        let max_scroll_h = (f32::from(vp.height) - y - 64.0).clamp(120.0, 340.0);

        let hid_ref = st.host_id.clone();
        let root_ref = repo.repo_root.clone();
        let hid_create = st.host_id.clone();
        let sid_create = st.session_id.clone();
        let root_create = repo.repo_root.clone();
        let name_create = repo.repo_name.clone();

        let wt_rows: Vec<AnyElement> = repo
            .worktrees
            .iter()
            .enumerate()
            .map(|(w_idx, wt)| {
                let wt_norm = crate::git::normalize_path_key(&wt.path);
                let is_current = wt_norm == st.active_wt_norm;
                let panes = host.panes_in_worktree(&wt.path, Some(&st.session_id));
                let pane_count = panes.len();
                let first_pane = panes.first().cloned();
                let single_pane = if pane_count == 1 {
                    panes.first().cloned()
                } else {
                    None
                };
                let tab_count = host.session_tabs_in_worktree(&st.session_id, &wt.path).len();

                let fg = if is_current { t.accent } else { t.text };
                let icon_fg = if is_current { t.accent } else { t.text_dim };
                let row_bg: Hsla = if is_current {
                    rgba((t.accent << 8) | if t.dark { 0x1A } else { 0x12 }).into()
                } else {
                    rgba(0x00000000).into()
                };
                let extra_dir: Option<String> = if !wt.dir_name.eq_ignore_ascii_case(&wt.branch)
                    && !wt.dir_name.eq_ignore_ascii_case(&repo.repo_name)
                {
                    Some(wt.dir_name.clone())
                } else {
                    None
                };

                let hid_wt = st.host_id.clone();
                let sid_wt = st.session_id.clone();
                let path_wt = wt.path.clone();

                let hid_new_tab = st.host_id.clone();
                let sid_new_tab = st.session_id.clone();
                let path_new_tab = wt.path.clone();

                let hid_del = st.host_id.clone();
                let sid_del = st.session_id.clone();
                let root_del = repo.repo_root.clone();
                let path_del = wt.path.clone();
                let dir_del = wt.dir_name.clone();
                let branch_del = wt.branch.clone();

                let pane_els: Vec<AnyElement> = if pane_count > 1 {
                    panes
                        .into_iter()
                        .enumerate()
                        .map(|(p_idx, p)| {
                            let is_this_pane =
                                p.block_id == st.block_id && p.session_id == st.session_id;
                            let other_session = if p.session_id != st.session_id {
                                Some(p.session_label.clone())
                            } else {
                                None
                            };
                            let hid_p = st.host_id.clone();
                            let sid_p = p.session_id.clone();
                            let wid_p = p.window_id.clone();
                            let bid_p = p.block_id.clone();
                            let status_kind = resolve_icon_status_kind(p.state.as_deref(), false);

                            div()
                                .id(SharedString::from(format!("pwt-pane-{w_idx}-{p_idx}")))
                                .w_full()
                                .px(px(6.0))
                                .py(px(3.5))
                                .rounded(px(5.5))
                                .cursor_pointer()
                                .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.focus_pane(
                                        hid_p.clone(),
                                        sid_p.clone(),
                                        wid_p.clone(),
                                        bid_p.clone(),
                                        cx,
                                    );
                                }))
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .w(px(14.0))
                                        .h(px(14.0))
                                        .child(pane_corner_badge(&p.program, 14.0, &t, status_kind)),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.0))
                                        .text_size(px(11.0))
                                        .font_weight(if is_this_pane {
                                            FontWeight::SEMIBOLD
                                        } else {
                                            FontWeight::NORMAL
                                        })
                                        .text_color(rgb(if is_this_pane { t.accent } else { t.text_dim }))
                                        .truncate()
                                        .child(p.pane_title),
                                )
                                .when_some(other_session, |el, slabel| {
                                    el.child(
                                        div()
                                            .flex_shrink_0()
                                            .max_w(px(72.0))
                                            .text_size(px(9.5))
                                            .text_color(rgb(t.text_faint))
                                            .truncate()
                                            .child(slabel),
                                    )
                                })
                                .into_any_element()
                        })
                        .collect()
                } else {
                    Vec::new()
                };

                let wt_row_group = SharedString::from(format!("pwt-grp-{w_idx}"));

                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap(px(1.0))
                    .child(
                        div()
                            .id(SharedString::from(format!("pwt-row-{w_idx}")))
                            .group(wt_row_group.clone())
                            .w_full()
                            .px(px(7.0))
                            .py(px(5.0))
                            .rounded(px(6.5))
                            .bg(row_bg)
                            .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.hovered_pane_wt_menu = None;
                                if let Some(ref p) = first_pane {
                                    this.focus_pane(
                                        hid_wt.clone(),
                                        p.session_id.clone(),
                                        p.window_id.clone(),
                                        p.block_id.clone(),
                                        cx,
                                    );
                                } else {
                                    this.select_session(hid_wt.clone(), sid_wt.clone(), cx);
                                    this.pending_focus_new_window =
                                        Some((hid_wt.clone(), sid_wt.clone()));
                                    let shell = this.default_shell_for_host(&hid_wt);
                                    this.backend.send(HostCommand::NewWindowAtCwd {
                                        host_id: hid_wt.clone(),
                                        session_id: sid_wt.clone(),
                                        cwd: path_wt.clone(),
                                        shell,
                                    });
                                    cx.notify();
                                }
                            }))
                            .child(icon_git_branch(icon_fg, 11.5))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .flex()
                                    .items_center()
                                    .gap(px(5.0))
                                    .child(
                                        div()
                                            .min_w(px(0.0))
                                            .text_size(px(12.0))
                                            .font_weight(if is_current {
                                                FontWeight::SEMIBOLD
                                            } else {
                                                FontWeight::NORMAL
                                            })
                                            .text_color(rgb(fg))
                                            .truncate()
                                            .child(wt.branch.clone()),
                                    )
                                    .when_some(extra_dir, |el, d| {
                                        el.child(
                                            div()
                                                .flex_shrink_0()
                                                .max_w(px(74.0))
                                                .text_size(px(10.0))
                                                .text_color(rgb(t.text_faint))
                                                .truncate()
                                                .child(d),
                                        )
                                    }),
                            )
                            .when_some(single_pane, |el, p| {
                                let sk = resolve_icon_status_kind(p.state.as_deref(), false);
                                el.child(
                                    div()
                                        .flex_shrink_0()
                                        .w(px(14.0))
                                        .h(px(14.0))
                                        .child(pane_corner_badge(&p.program, 14.0, &t, sk)),
                                )
                            })
                            .when(pane_count > 1, |el| {
                                el.child(
                                    div()
                                        .flex_shrink_0()
                                        .text_size(px(10.0))
                                        .text_color(rgb(t.text_faint))
                                        .child(format!("{pane_count}")),
                                )
                            })
                            // Subtle hover actions: + New Tab / × Delete
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .flex()
                                    .items_center()
                                    .gap(px(1.0))
                                    .opacity(0.45)
                                    .group_hover(wt_row_group, |s| s.opacity(1.0))
                                    .child(
                                        div()
                                            .id(SharedString::from(format!("pwt-newtab-{w_idx}")))
                                            .w(px(18.0))
                                            .h(px(18.0))
                                            .rounded(px(4.5))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .cursor_pointer()
                                            .hover(move |s| s.bg(rgb(t.sidebar_active)))
                                            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                                cx.stop_propagation();
                                            })
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                cx.stop_propagation();
                                                this.hovered_pane_wt_menu = None;
                                                this.select_session(
                                                    hid_new_tab.clone(),
                                                    sid_new_tab.clone(),
                                                    cx,
                                                );
                                                this.pending_focus_new_window =
                                                    Some((hid_new_tab.clone(), sid_new_tab.clone()));
                                                let shell = this.default_shell_for_host(&hid_new_tab);
                                                this.backend.send(HostCommand::NewWindowAtCwd {
                                                    host_id: hid_new_tab.clone(),
                                                    session_id: sid_new_tab.clone(),
                                                    cwd: path_new_tab.clone(),
                                                    shell,
                                                });
                                                cx.notify();
                                            }))
                                            .child(icon_plus(t.text_dim, 10.5)),
                                    )
                                    .when(!wt.is_main, |el| {
                                        el.child(
                                            div()
                                                .id(SharedString::from(format!("pwt-del-{w_idx}")))
                                                .w(px(18.0))
                                                .h(px(18.0))
                                                .rounded(px(4.5))
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .cursor_pointer()
                                                .hover(move |s| {
                                                    s.bg(rgba((t.error << 8) | 0x24))
                                                })
                                                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                                    cx.stop_propagation();
                                                })
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    this.open_delete_worktree_modal(
                                                        hid_del.clone(),
                                                        sid_del.clone(),
                                                        root_del.clone(),
                                                        path_del.clone(),
                                                        dir_del.clone(),
                                                        branch_del.clone(),
                                                        tab_count,
                                                        cx,
                                                    );
                                                }))
                                                .child(icon_close(t.text_faint, 10.0)),
                                        )
                                    }),
                            ),
                    )
                    // Grouped panes when this worktree has 2+ panes
                    .when(!pane_els.is_empty(), |el| {
                        el.child(
                            div()
                                .ml(px(12.0))
                                .pl(px(7.0))
                                .border_l_1()
                                .border_color(rgb(t.border_subtle))
                                .flex()
                                .flex_col()
                                .gap(px(1.0))
                                .children(pane_els),
                        )
                    })
                    .into_any_element()
            })
            .collect();

        div()
            .id("pane-wt-hover-wrapper")
            .occlude()
            .absolute()
            .left(px(x))
            .top(px(y))
            .pt(px(5.0))
            .on_scroll(|_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                this.hover_pane_wt_menu(*hovered, cx);
            }))
            .child(
                div()
                    .id("pane-wt-hover-card")
                    .w(px(menu_w))
                    .rounded(px(10.0))
                    .bg(rgb(t.sidebar_bg))
                    .border_1()
                    .border_color(rgb(t.border))
                    .shadow_lg()
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    // Compact scrollable worktree list
                    .child(
                        div()
                            .id("pane-wt-hover-scroll")
                            .max_h(px(max_scroll_h))
                            .overflow_y_scroll()
                            .p(px(5.0))
                            .flex()
                            .flex_col()
                            .gap(px(1.5))
                            .children(wt_rows),
                    )
                    // Minimal footer: New Worktree + Refresh
                    .child(
                        div()
                            .px(px(5.0))
                            .py(px(4.0))
                            .border_t_1()
                            .border_color(rgb(t.border_subtle))
                            .flex()
                            .items_center()
                            .gap(px(4.0))
                            .child(
                                div()
                                    .id("pwt-create-btn")
                                    .flex_1()
                                    .px(px(7.0))
                                    .py(px(4.5))
                                    .rounded(px(6.0))
                                    .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                    .cursor_pointer()
                                    .flex()
                                    .items_center()
                                    .gap(px(5.5))
                                    .text_size(px(11.5))
                                    .text_color(rgb(t.text_dim))
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.open_create_worktree_modal(
                                            hid_create.clone(),
                                            sid_create.clone(),
                                            root_create.clone(),
                                            name_create.clone(),
                                            window,
                                            cx,
                                        );
                                    }))
                                    .child(icon_plus(t.text_dim, 11.0))
                                    .child(lang.pick("New Worktree…", "新建 Worktree…")),
                            )
                            .child(
                                div()
                                    .id("pwt-refresh-btn")
                                    .flex_shrink_0()
                                    .w(px(22.0))
                                    .h(px(22.0))
                                    .rounded(px(5.5))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                    .on_click(cx.listener(move |this, _, _, _| {
                                        this.backend.send(HostCommand::RefreshWorktrees {
                                            host_id: hid_ref.clone(),
                                            cwd: root_ref.clone(),
                                        });
                                    }))
                                    .child(icon_refresh(t.text_faint, 11.0)),
                            ),
                    )
                    .with_animation(
                        "pane-wt-hover-in",
                        Animation::new(Duration::from_millis(120)).with_easing(ease_out_quint()),
                        |el, d| el.mt(px(-4.0 * (1.0 - d))).opacity(d),
                    ),
            )
            .into_any_element()
    }

    pub(super) fn default_shell_for_host(&self, host_id: &str) -> Option<ShellProfile> {
        let prof_id = self.config.host_default_shells.get(host_id)?;
        self.snapshots
            .iter()
            .find(|h| h.config.id == host_id)
            .and_then(|h| h.shell_catalog.find(prof_id))
            .cloned()
    }

    pub(super) fn render_shell_picker_popover(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.theme;
        let lang = self.lang();
        let is_windows = cfg!(target_os = "windows")
            || (cfg!(target_os = "linux")
                && matches!(window.window_decorations(), gpui::Decorations::Client { .. }));
        let active_host = self
            .selected_host_id
            .as_deref()
            .and_then(|hid| self.snapshots.iter().find(|h| h.config.id == hid))
            .cloned();
        let active_sid = self.selected_session_id.clone();
        let right_offset = if is_windows { 148.0 } else { 44.0 };

        div()
            .id("shell-picker-backdrop")
            .occlude()
            .absolute()
            .inset_0()
            .on_scroll(|_, _, cx| cx.stop_propagation())
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.shell_picker_open = false;
                    cx.notify();
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, _, _, cx| {
                    this.shell_picker_open = false;
                    cx.notify();
                }),
            )
            .child(
                div()
                    .id("shell-picker-card")
                    .absolute()
                    .top(px(44.0))
                    .right(px(right_offset))
                    .w(px(270.0))
                    .max_h(px(380.0))
                    .rounded(px(12.0))
                    .bg(rgb(t.sidebar_bg))
                    .border_1()
                    .border_color(rgb(t.border))
                    .shadow_lg()
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .when_some(active_host, |card, host| {
                        let hid = host.config.id.clone();
                        let hid_ref = hid.clone();
                        let os_tag = match host.shell_catalog.os {
                            RemoteOs::Windows => "Windows",
                            RemoteOs::MacOs => "macOS",
                            RemoteOs::Linux => "Linux",
                            RemoteOs::Unknown => "",
                        };
                        let cur_default = self.config.host_default_shells.get(&hid).cloned();
                        let profiles = host.shell_catalog.profiles.clone();
                        let probed = host.shell_catalog.probed;
                        let hid_srv = hid.clone();
                        let sid_srv = active_sid.clone();
                        let srv_is_default = cur_default.is_none();
                        let hid_clr = hid.clone();

                        card.child(
                            div()
                                .px(px(11.0))
                                .py(px(8.0))
                                .border_b_1()
                                .border_color(rgb(t.border_subtle))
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
                                        .gap(px(6.0))
                                        .child(
                                            div()
                                                .text_size(px(11.5))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(rgb(t.text))
                                                .truncate()
                                                .child(lang.pick("New Tab Shell", "新建标签页 Shell")),
                                        )
                                        .when(!os_tag.is_empty(), |row| {
                                            row.child(
                                                div()
                                                    .px(px(5.0))
                                                    .py(px(1.0))
                                                    .rounded(px(4.0))
                                                    .bg(rgb(t.sidebar_hover))
                                                    .text_size(px(9.5))
                                                    .text_color(rgb(t.text_dim))
                                                    .child(os_tag),
                                            )
                                        }),
                                )
                                .child(
                                    div()
                                        .id("shell-picker-refresh")
                                        .w(px(22.0))
                                        .h(px(22.0))
                                        .rounded(px(6.0))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .cursor_pointer()
                                        .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                        .tooltip(hover_tooltip(
                                            lang.pick("Refresh Shells", "刷新可用 Shell"),
                                            None,
                                            t,
                                        ))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.backend.send(HostCommand::RefreshShellProfiles {
                                                host_id: hid_ref.clone(),
                                            });
                                            cx.notify();
                                        }))
                                        .child(icon_refresh(t.text_dim, 12.0)),
                                ),
                        )
                        .child(
                            div()
                                .id("shell-picker-list")
                                .flex_1()
                                .overflow_y_scroll()
                                .p(px(6.0))
                                .flex()
                                .flex_col()
                                .gap(px(2.0))
                                // Server default shell row
                                .child(
                                    div()
                                        .id("shell-opt-default")
                                        .px(px(8.0))
                                        .py(px(6.0))
                                        .rounded(px(7.0))
                                        .cursor_pointer()
                                        .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .gap(px(6.0))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.shell_picker_open = false;
                                            if let Some(ref sid) = sid_srv {
                                                this.pending_focus_new_window =
                                                    Some((hid_srv.clone(), sid.clone()));
                                                this.backend.send(HostCommand::NewWindow {
                                                    host_id: hid_srv.clone(),
                                                    session_id: sid.clone(),
                                                    anchor_block_id: this.focused_block_id.clone(),
                                                    shell: None,
                                                });
                                            }
                                            cx.notify();
                                        }))
                                        .child(
                                            div()
                                                .flex()
                                                .items_center()
                                                .gap(px(7.0))
                                                .child(
                                                    div()
                                                        .w(px(28.0))
                                                        .h(px(18.0))
                                                        .rounded(px(4.0))
                                                        .bg(rgb(t.sidebar_active))
                                                        .flex()
                                                        .items_center()
                                                        .justify_center()
                                                        .text_size(px(9.5))
                                                        .font_weight(FontWeight::MEDIUM)
                                                        .text_color(rgb(t.text_dim))
                                                        .child("auto"),
                                                )
                                                .child(
                                                    div()
                                                        .text_size(px(12.0))
                                                        .text_color(rgb(t.text))
                                                        .child(lang.pick("Host Default", "主机默认")),
                                                ),
                                        )
                                        .child(
                                            div()
                                                .id("shell-pin-default")
                                                .px(px(5.0))
                                                .py(px(1.5))
                                                .rounded(px(4.0))
                                                .bg(if srv_is_default {
                                                    rgba(t.accent_soft)
                                                } else {
                                                    rgba(0x00000000)
                                                })
                                                .text_size(px(10.0))
                                                .text_color(rgb(if srv_is_default {
                                                    t.accent
                                                } else {
                                                    t.text_faint
                                                }))
                                                .cursor_pointer()
                                                .hover(move |s| s.bg(rgb(t.sidebar_active)))
                                                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                                    cx.stop_propagation()
                                                })
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    this.config.host_default_shells.remove(&hid_clr);
                                                    let _ = this.config.save();
                                                    cx.notify();
                                                }))
                                                .child(if srv_is_default {
                                                    lang.pick("Default", "默认")
                                                } else {
                                                    lang.pick("Set", "设为默认")
                                                }),
                                        ),
                                )
                                .children(profiles.iter().enumerate().map(|(idx, prof)| {
                                    let is_def = cur_default.as_deref() == Some(prof.id.as_str());
                                    let hid_p = hid.clone();
                                    let sid_p = active_sid.clone();
                                    let prof_launch = prof.clone();
                                    let hid_pin = hid.clone();
                                    let pid_pin = prof.id.clone();
                                    let tag = prof.short_tag();
                                    let label = prof.label.clone();

                                    div()
                                        .id(SharedString::from(format!("shell-opt-{idx}")))
                                        .px(px(8.0))
                                        .py(px(6.0))
                                        .rounded(px(7.0))
                                        .cursor_pointer()
                                        .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .gap(px(6.0))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.shell_picker_open = false;
                                            if let Some(ref sid) = sid_p {
                                                this.pending_focus_new_window =
                                                    Some((hid_p.clone(), sid.clone()));
                                                this.backend.send(HostCommand::NewWindow {
                                                    host_id: hid_p.clone(),
                                                    session_id: sid.clone(),
                                                    anchor_block_id: this.focused_block_id.clone(),
                                                    shell: Some(prof_launch.clone()),
                                                });
                                            }
                                            cx.notify();
                                        }))
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w(px(0.0))
                                                .flex()
                                                .items_center()
                                                .gap(px(7.0))
                                                .child(
                                                    div()
                                                        .flex_shrink_0()
                                                        .w(px(28.0))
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
                                                        .flex_1()
                                                        .min_w(px(0.0))
                                                        .text_size(px(12.0))
                                                        .text_color(rgb(t.text))
                                                        .truncate()
                                                        .child(label),
                                                ),
                                        )
                                        .child(
                                            div()
                                                .id(SharedString::from(format!("shell-pin-{idx}")))
                                                .flex_shrink_0()
                                                .px(px(5.0))
                                                .py(px(1.5))
                                                .rounded(px(4.0))
                                                .bg(if is_def {
                                                    rgba(t.accent_soft)
                                                } else {
                                                    rgba(0x00000000)
                                                })
                                                .text_size(px(10.0))
                                                .text_color(rgb(if is_def {
                                                    t.accent
                                                } else {
                                                    t.text_faint
                                                }))
                                                .cursor_pointer()
                                                .hover(move |s| s.bg(rgb(t.sidebar_active)))
                                                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                                    cx.stop_propagation()
                                                })
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    if this
                                                        .config
                                                        .host_default_shells
                                                        .get(&hid_pin)
                                                        .map(String::as_str)
                                                        == Some(pid_pin.as_str())
                                                    {
                                                        this.config.host_default_shells.remove(&hid_pin);
                                                    } else {
                                                        this.config
                                                            .host_default_shells
                                                            .insert(hid_pin.clone(), pid_pin.clone());
                                                    }
                                                    let _ = this.config.save();
                                                    cx.notify();
                                                }))
                                                .child(if is_def {
                                                    lang.pick("Default", "默认")
                                                } else {
                                                    lang.pick("Set", "设为默认")
                                                }),
                                        )
                                }))
                                .when(profiles.is_empty(), |list| {
                                    list.child(
                                        div()
                                            .px(px(8.0))
                                            .py(px(10.0))
                                            .text_size(px(11.0))
                                            .text_color(rgb(t.text_faint))
                                            .child(if probed {
                                                lang.pick(
                                                    "No extra shells detected — click refresh",
                                                    "未检测到其他 Shell，可点击右上角刷新",
                                                )
                                            } else {
                                                lang.pick(
                                                    "Detecting installed shells…",
                                                    "正在探测主机可用 Shell…",
                                                )
                                            }),
                                    )
                                }),
                        )
                    }),
            )
    }
}
