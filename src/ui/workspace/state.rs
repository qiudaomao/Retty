use super::*;

pub(super) fn rendered_window_block_ids(
    win: &WindowView,
    blocks: &HashMap<String, BlockMeta>,
) -> Vec<String> {
    if let Some(zoomed) = win.zoomed_block_id.as_deref() {
        return vec![zoomed.to_string()];
    }
    let mut out = Vec::new();
    if let Some(layout) = win.tiled_layout() {
        for (bid, _) in layout.leaves() {
            if !out.contains(&bid) {
                out.push(bid);
            }
        }
    }
    let floating = win.floating_layers();
    for layer in &floating {
        if let Some(ref layout) = layer.layout {
            for (bid, _) in layout.leaves() {
                if !out.contains(&bid) {
                    out.push(bid);
                }
            }
        } else if let Some(b) = layer.blocks.first() {
            if !out.contains(&b.block_id) {
                out.push(b.block_id.clone());
            }
        }
    }
    if out.is_empty() {
        if let Some(bid) = representative_block(win, blocks) {
            out.push(bid);
        }
    }
    out
}

pub(super) fn pick_rendered_window_block(
    win: &WindowView,
    blocks: &HashMap<String, BlockMeta>,
    remembered_bid: Option<&str>,
) -> Option<String> {
    let rendered = rendered_window_block_ids(win, blocks);
    if rendered.is_empty() {
        return None;
    }
    remembered_bid
        .filter(|b| rendered.iter().any(|r| r == b))
        .map(String::from)
        .or_else(|| {
            win.focused_block_id
                .as_deref()
                .filter(|b| rendered.iter().any(|r| r == b))
                .map(String::from)
        })
        .or_else(|| {
            representative_block(win, blocks)
                .filter(|b| rendered.iter().any(|r| r == b))
        })
        .or_else(|| rendered.into_iter().next())
}

impl WorkspaceView {
    pub(super) fn refresh_from_backend(&mut self, cx: &mut Context<Self>) {
        let prev = std::mem::replace(&mut self.snapshots, Arc::new(self.backend.snapshots()));
        self.config.hosts = self.snapshots.iter().map(|h| h.config.clone()).collect();
        self.track_transitions(&prev, cx);
        self.check_pending_server_install_guides();
        self.try_restore_last_selection(cx);
        self.ensure_valid_selection();

        // Check completion of any in-flight Git worktree create/delete operation
        let pending_wt_req = match self.worktree_modal.as_ref() {
            Some(WorktreeModalState::Create { request_id, .. }) => *request_id,
            Some(WorktreeModalState::Delete { request_id, .. }) => *request_id,
            None => None,
        };
        if let Some(req_id) = pending_wt_req {
            if let Some(res) = self.backend.take_worktree_op(req_id) {
                if res.ok {
                    self.worktree_modal = None;
                    self.pending_terminal_focus = true;
                } else if let Some(ref mut modal) = self.worktree_modal {
                    match modal {
                        WorktreeModalState::Create { submitting, request_id, error, .. }
                        | WorktreeModalState::Delete { submitting, request_id, error, .. } => {
                            *submitting = false;
                            *request_id = None;
                            *error = res.message;
                        }
                    }
                }
            }
        }

        let font_size = self.config.font_size;
        let font_family = self.config.font_family.clone();
        let theme = self.theme;
        let lang = self.lang();
        let copy_on_select = self.config.copy_on_select;
        let focused = self.focused_block_id.clone();
        for ((_, bid), entity) in &self.terminals {
            let is_focused = focused.as_deref() == Some(bid.as_str());
            entity.update(cx, |tv, cx| {
                if tv.sync_appearance(font_size, &font_family, theme, lang, copy_on_select, is_focused) {
                    cx.notify();
                }
            });
        }
        cx.notify();
    }

    /// Detect newly added, removed, moved, or zoomed sessions/tabs/panes to trigger GPUI animations.
    pub(super) fn track_transitions(&mut self, prev: &[HostSnapshot], cx: &mut Context<Self>) {
        let mut added_sessions = Vec::new();
        let mut removed_sessions = Vec::new();
        let mut added_windows: Vec<(String, String, String)> = Vec::new();
        let mut removed_tabs = Vec::new();
        let mut added_blocks: Vec<(String, String, String, String)> = Vec::new();
        let mut moved_block_ids: Vec<(String, String)> = Vec::new();
        let mut auto_chat_blocks: Vec<(String, String)> = Vec::new();
        let mut exited_chat_blocks: Vec<(String, String)> = Vec::new();
        let mut cleared_agent_usage_blocks: Vec<(String, String)> = Vec::new();
        let mut zoom_changed = false;

        for h in self.snapshots.iter() {
            if h.status != ConnStatus::Online {
                continue;
            }
            let hid = &h.config.id;
            let first_load = !self.seeded_hosts.contains(hid);
            let prev_host = prev.iter().find(|p| p.config.id == *hid);

            for (bid, meta) in &h.blocks {
                let cur_agent = retty_core::agent_chat::detect_pane_agent(Some(meta));
                let prev_agent = prev_host
                    .and_then(|ph| ph.blocks.get(bid))
                    .map(|pm| retty_core::agent_chat::detect_pane_agent(Some(pm)))
                    .unwrap_or(retty_core::agent_chat::AgentKind::Unknown);

                if !first_load
                    && self.config.auto_switch_agent_chat
                    && cur_agent != retty_core::agent_chat::AgentKind::Unknown
                    && prev_agent == retty_core::agent_chat::AgentKind::Unknown
                {
                    auto_chat_blocks.push((hid.clone(), bid.clone()));
                }

                if cur_agent == retty_core::agent_chat::AgentKind::Unknown {
                    let key = (hid.clone(), bid.clone());
                    if (first_load || prev_agent != retty_core::agent_chat::AgentKind::Unknown)
                        && self.agent_chat_panes.contains(&key)
                    {
                        exited_chat_blocks.push(key.clone());
                    }
                    if prev_agent != retty_core::agent_chat::AgentKind::Unknown {
                        cleared_agent_usage_blocks.push(key);
                    }
                }
            }

            if !first_load
                && !self.last_window_active
                && (self.config.notify_on_blocked || self.config.notify_on_done)
            {
                let lang = self.lang();
                for (bid, meta) in &h.blocks {
                    let cur_top = meta.top_status();
                    let cur_state = cur_top.map(|s| s.state.as_str());
                    let prev_state = prev_host
                        .and_then(|ph| ph.blocks.get(bid))
                        .and_then(|pm| pm.top_status())
                        .map(|s| s.state.as_str());
                    if cur_state != prev_state {
                        let should_notify = match cur_state {
                            Some("blocked") => self.config.notify_on_blocked,
                            Some("done") => self.config.notify_on_done,
                            _ => false,
                        };
                        if should_notify {
                            let sess_lbl = h
                                .sessions
                                .iter()
                                .find(|s| s.session_id == meta.session_id)
                                .map(|s| s.label.as_str())
                                .filter(|s| !s.trim().is_empty())
                                .unwrap_or("Default");
                            let title = format!("{} · {}", h.config.label, sess_lbl);
                            let default_msg = if cur_state == Some("blocked") {
                                lang.pick("Agent needs your input", "Agent 等待你的确认")
                            } else {
                                lang.pick("Task completed", "任务已完成")
                            };
                            let detail = cur_top
                                .and_then(|s| s.title.as_deref())
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .unwrap_or(default_msg);
                            let prog = display_program(Some(meta));
                            let body = if prog.is_empty() {
                                detail.to_string()
                            } else {
                                format!("{prog}: {detail}")
                            };
                            let key = format!("{bid}:{}", cur_state.unwrap_or(""));
                            crate::notify::send_desktop_notification(&key, &title, &body);
                        }
                    }
                }
            }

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
            let mut seen_bids_this_pass = HashSet::new();
            for (sid, view) in &h.views {
                let prev_view = prev_host.and_then(|ph| ph.views.get(sid));
                for w in &view.windows {
                    let wkey = (hid.clone(), w.window_id.clone());
                    current_wids.insert(w.window_id.clone());
                    if !self.known_windows.contains(&wkey) {
                        self.known_windows.insert(wkey.clone());
                        if !first_load {
                            added_windows.push((hid.clone(), sid.clone(), w.window_id.clone()));
                        }
                    }
                    // Detect zoom / unzoom changes
                    let prev_z = self.last_zoomed.insert(wkey, w.zoomed_block_id.clone());
                    if !first_load {
                        if let Some(old_z) = prev_z {
                            if old_z != w.zoomed_block_id {
                                zoom_changed = true;
                            }
                        }
                    }
                    for b in w.terminal_blocks() {
                        current_bids.insert(b.block_id.clone());
                        if !seen_bids_this_pass.insert(b.block_id.clone()) {
                            continue;
                        }
                        let bkey = (hid.clone(), b.block_id.clone());
                        match self.known_blocks.get(&bkey) {
                            None => {
                                self.known_blocks.insert(bkey, w.window_id.clone());
                                if !first_load {
                                    added_blocks.push((
                                        hid.clone(),
                                        sid.clone(),
                                        w.window_id.clone(),
                                        b.block_id.clone(),
                                    ));
                                }
                            }
                            Some(old_wid) if old_wid != &w.window_id => {
                                self.known_blocks.insert(bkey.clone(), w.window_id.clone());
                                if !first_load {
                                    moved_block_ids.push(bkey);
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
                                let old_wkey = (hid.clone(), old_w.window_id.clone());
                                self.known_windows.remove(&old_wkey);
                                self.last_zoomed.remove(&old_wkey);
                                if !self
                                    .exiting_tabs
                                    .iter()
                                    .any(|et| et.host_id == *hid && et.window_id == old_w.window_id)
                                {
                                    let meta = prev_host
                                        .and_then(|ph| representative_block(old_w, &ph.blocks).and_then(|id| ph.blocks.get(&id)));
                                    removed_tabs.push(ExitingTab {
                                        host_id: hid.clone(),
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
            self.closing_blocks
                .retain(|(ch, cb)| ch != hid || current_bids.contains(cb));
            self.seeded_hosts.insert(hid.clone());
        }

        if zoom_changed {
            self.trigger_zoom_anim();
        }
        if !auto_chat_blocks.is_empty() || !exited_chat_blocks.is_empty() {
            let mut changed = false;
            for key in auto_chat_blocks {
                if self.agent_chat_panes.insert(key) {
                    changed = true;
                }
            }
            for key in exited_chat_blocks {
                if self.agent_chat_panes.remove(&key) {
                    changed = true;
                }
                self.agent_chats.remove(&key);
                self.terminal_agent_usage.remove(&key);
                self.terminal_usage_last_poll.remove(&key);
            }
            if changed {
                self.persist_agent_chat_panes();
                self.pending_terminal_focus = true;
            }
        }
        for key in cleared_agent_usage_blocks {
            self.agent_chats.remove(&key);
            self.terminal_agent_usage.remove(&key);
            self.terminal_usage_last_poll.remove(&key);
        }

        // Sync live pane status to all AgentChatPaneViews with queued messages (even when hidden
        // in another tab, another session, or Terminal mode) so queued prompts auto-flush reliably.
        let queued_chat_entries: Vec<((String, String), Entity<AgentChatPaneView>)> = self
            .agent_chats
            .iter()
            .filter(|(_, chat)| chat.read(cx).needs_background_queue_sync())
            .map(|(k, chat)| (k.clone(), chat.clone()))
            .collect();
        for ((hid, bid), chat) in queued_chat_entries {
            let Some(host) = self.snapshots.iter().find(|h| h.config.id == hid) else {
                chat.update(cx, |v, cx| v.clear_queued_messages(cx));
                continue;
            };
            if host.status != ConnStatus::Online {
                chat.update(cx, |v, cx| {
                    v.sync_background_queue_state(
                        "",
                        false,
                        None,
                        retty_core::agent_chat::AgentKind::Unknown,
                        cx,
                    );
                });
                continue;
            }
            let Some(meta) = host.blocks.get(&bid) else {
                chat.update(cx, |v, cx| v.clear_queued_messages(cx));
                continue;
            };
            let cur_agent = retty_core::agent_chat::detect_pane_agent(Some(meta));
            let status = meta.top_status().map(|s| s.state.clone());
            let sid = meta.session_id.clone();
            chat.update(cx, |v, cx| {
                v.sync_background_queue_state(&sid, true, status, cur_agent, cx);
            });
        }
        for (hid, bid) in moved_block_ids {
            self.mark_block_moved(hid, bid, cx);
        }
        for key in &added_sessions {
            let key = key.clone();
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
        if let Some(target_hid) = self.pending_focus_new_session.clone() {
            if let Some((hid, sid)) = added_sessions.iter().find(|(h, _)| h == &target_hid).cloned() {
                self.pending_focus_new_session = None;
                self.select_session(hid, sid, cx);
            }
        }
        if let Some((target_hid, target_sid)) = self.pending_focus_new_window.clone() {
            if let Some((_, _, new_wid)) = added_windows
                .iter()
                .find(|(h, s, _)| h == &target_hid && s == &target_sid)
                .cloned()
            {
                self.pending_focus_new_window = None;
                if self.selected_host_id.as_deref() == Some(target_hid.as_str())
                    && self.selected_session_id.as_deref() == Some(target_sid.as_str())
                {
                    self.select_window(new_wid, cx);
                }
            }
        }
        if let Some((target_hid, target_sid)) = self.pending_focus_new_block.clone() {
            if let Some((h, s, w, b)) = added_blocks
                .iter()
                .find(|(h, s, _, _)| h == &target_hid && s == &target_sid)
                .cloned()
            {
                self.pending_focus_new_block = None;
                if self.selected_host_id.as_deref() == Some(h.as_str())
                    && self.selected_session_id.as_deref() == Some(s.as_str())
                {
                    self.focus_pane(h, s, w, b, cx);
                }
            }
        }

        for (hid, _, wid) in added_windows {
            let key = (hid, wid);
            self.entering_windows.insert(key.clone());
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(Duration::from_millis(220)).await;
                let _ = this.update(cx, |v, cx| {
                    v.entering_windows.remove(&key);
                    cx.notify();
                });
            })
            .detach();
        }
        for ex in removed_tabs {
            let hid = ex.host_id.clone();
            let wid = ex.window_id.clone();
            self.exiting_tabs.push(ex);
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(Duration::from_millis(180)).await;
                let _ = this.update(cx, |v, cx| {
                    v.exiting_tabs
                        .retain(|e| !(e.host_id == hid && e.window_id == wid));
                    cx.notify();
                });
            })
            .detach();
        }
        for (hid, _, _, bid) in added_blocks {
            let key = (hid, bid);
            self.entering_blocks.insert(key.clone());
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(Duration::from_millis(240)).await;
                let _ = this.update(cx, |v, cx| {
                    v.entering_blocks.remove(&key);
                    cx.notify();
                });
            })
            .detach();
        }
    }

    pub(super) fn mark_block_moved(&mut self, host_id: String, block_id: String, cx: &mut Context<Self>) {
        self.move_anim_seq = self.move_anim_seq.wrapping_add(1);
        let seq = self.move_anim_seq;
        let key = (host_id, block_id);
        self.moved_blocks.insert(key.clone(), seq);
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(240)).await;
            let _ = this.update(cx, |v, _| {
                if v.moved_blocks.get(&key).copied() == Some(seq) {
                    v.moved_blocks.remove(&key);
                }
            });
        })
        .detach();
    }

    /// Animate a pane fading/shrinking out smoothly for 130ms before sending CloseBlock to Rex.
    /// Keeps the pane hidden in `closing_blocks` until the backend actually removes it from the
    /// snapshot (avoiding a 1-frame full-opacity flash on floating/tiled panes while awaiting RPC).
    pub(super) fn close_block_animated(&mut self, host_id: String, session_id: String, block_id: String, cx: &mut Context<Self>) {
        let key = (host_id.clone(), block_id.clone());
        if !self.closing_blocks.insert(key.clone()) {
            return;
        }
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(130)).await;
            let _ = this.update(cx, |v, _| {
                v.backend.send(HostCommand::CloseBlock {
                    host_id,
                    session_id,
                    block_id,
                });
            });
            // Safety fallback: only unhide if the server failed to close the pane after 2.5s.
            cx.background_executor().timer(Duration::from_millis(2500)).await;
            let _ = this.update(cx, |v, cx| {
                if v.closing_blocks.remove(&key) {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Animate a tab shrinking out smoothly as CloseWindow is sent to Rex.
    pub(super) fn close_window_animated(
        &mut self,
        host_id: String,
        session_id: String,
        window_id: String,
        title: String,
        program: String,
        cx: &mut Context<Self>,
    ) {
        if !self
            .exiting_tabs
            .iter()
            .any(|e| e.host_id == host_id && e.window_id == window_id)
        {
            self.exiting_tabs.push(ExitingTab {
                host_id: host_id.clone(),
                session_id: session_id.clone(),
                window_id: window_id.clone(),
                title,
                program,
            });
            let hid = host_id.clone();
            let wid = window_id.clone();
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(Duration::from_millis(170)).await;
                let _ = this.update(cx, |v, cx| {
                    v.exiting_tabs
                        .retain(|e| !(e.host_id == hid && e.window_id == wid));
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

    pub(super) fn record_selection_memory(&mut self) {
        if let (Some(hid), Some(sid), Some(wid)) = (
            self.selected_host_id.clone(),
            self.selected_session_id.clone(),
            self.selected_window_id.clone(),
        ) {
            self.session_selected_window
                .insert((hid.clone(), sid.clone()), wid.clone());
            if let Some(bid) = self.focused_block_id.clone() {
                self.window_focused_block.insert((hid, sid, wid), bid);
            }
        }
    }

    pub(super) fn persist_last_selection(&mut self) {
        self.record_selection_memory();
        if self.config.last_host_id == self.selected_host_id
            && self.config.last_session_id == self.selected_session_id
            && self.config.last_window_id == self.selected_window_id
            && self.config.last_block_id == self.focused_block_id
        {
            return;
        }
        self.config.last_host_id = self.selected_host_id.clone();
        self.config.last_session_id = self.selected_session_id.clone();
        self.config.last_window_id = self.selected_window_id.clone();
        self.config.last_block_id = self.focused_block_id.clone();
        // Reload latest disk config before writing so host edits from Backend::persist_hosts aren't clobbered.
        let mut disk = AppConfig::load();
        disk.last_host_id = self.config.last_host_id.clone();
        disk.last_session_id = self.config.last_session_id.clone();
        disk.last_window_id = self.config.last_window_id.clone();
        disk.last_block_id = self.config.last_block_id.clone();
        let _ = disk.save();
    }

    pub(super) fn try_restore_last_selection(&mut self, cx: &mut Context<Self>) {
        let Some(target) = self.pending_restore.clone() else {
            return;
        };
        let Some(host) = self.snapshots.iter().find(|h| h.config.id == target.host_id) else {
            // Host no longer exists in config
            self.pending_restore = None;
            return;
        };
        if host.status != ConnStatus::Online {
            // Still connecting (or temporarily offline): wait for it to come online without clobbering config.
            return;
        }
        if !host.sessions.iter().any(|s| s.session_id == target.session_id) {
            // Saved session was closed while Retty wasn't running
            self.pending_restore = None;
            return;
        }
        let Some(view) = host.views.get(&target.session_id) else {
            // Session list arrived, wait for its SessionView snapshot to arrive right after
            return;
        };

        let chosen_win = target
            .window_id
            .as_deref()
            .and_then(|wid| {
                view.windows
                    .iter()
                    .enumerate()
                    .find(|(_, w)| w.window_id == wid)
            })
            .or_else(|| {
                view.active_window_id.as_deref().and_then(|aid| {
                    view.windows
                        .iter()
                        .enumerate()
                        .find(|(_, w)| w.window_id == aid)
                })
            })
            .or_else(|| view.windows.first().map(|w| (0, w)));

        let (win_idx, wid, bid) = if let Some((idx, w)) = chosen_win {
            let block = target
                .block_id
                .as_deref()
                .filter(|b| w.terminal_blocks().iter().any(|tb| tb.block_id == *b))
                .map(String::from)
                .or_else(|| representative_block(w, &host.blocks));
            (Some(idx), Some(w.window_id.clone()), block)
        } else {
            (None, None, None)
        };

        self.selected_host_id = Some(target.host_id.clone());
        self.selected_session_id = Some(target.session_id.clone());
        self.selected_window_id = wid.clone();
        self.focused_block_id = bid;
        self.pending_terminal_focus = true;
        self.pending_restore = None;
        if let Some(idx) = win_idx {
            self.tab_scroll_handle.scroll_to_item(idx);
        }
        self.invalidate_window_terminal_sizes(
            &target.host_id,
            &target.session_id,
            wid.as_deref(),
            cx,
        );
        self.own_active_window_blocks();
        self.persist_last_selection();
    }

    pub(super) fn own_active_window_blocks(&self) {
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
        let active_win = self
            .selected_window_id
            .as_deref()
            .and_then(|wid| view.windows.iter().find(|w| w.window_id == wid))
            .or_else(|| view.windows.first());
        if let Some(win) = active_win {
            for blk in win.terminal_blocks() {
                self.backend.mark_seen(hid, &blk.block_id);
                self.backend.send(HostCommand::OwnBlock {
                    host_id: hid.to_string(),
                    session_id: sid.to_string(),
                    block_id: blk.block_id.clone(),
                });
            }
        }
    }

    pub(super) fn ensure_valid_selection(&mut self) {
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
            let hid = host.config.id.clone();
            if let Some(v) = host.views.get(&sid) {
                let win_valid = self
                    .selected_window_id
                    .as_deref()
                    .map(|wid| v.windows.iter().any(|w| w.window_id == wid))
                    .unwrap_or(false);
                if !win_valid {
                    let remembered_wid = self
                        .session_selected_window
                        .get(&(hid.clone(), sid.clone()))
                        .map(String::as_str);
                    let active_win = remembered_wid
                        .and_then(|rwid| v.windows.iter().find(|w| w.window_id == rwid))
                        .or_else(|| {
                            v.active_window_id
                                .as_deref()
                                .and_then(|aid| v.windows.iter().find(|w| w.window_id == aid))
                        })
                        .or_else(|| v.windows.first());
                    let chosen_wid = active_win.map(|w| w.window_id.clone());
                    let chosen_bid = active_win.and_then(|w| {
                        let rbid = self
                            .window_focused_block
                            .get(&(hid.clone(), sid.clone(), w.window_id.clone()))
                            .map(String::as_str);
                        pick_rendered_window_block(w, &host.blocks, rbid)
                    });
                    self.selected_window_id = chosen_wid;
                    self.focused_block_id = chosen_bid;
                    self.pending_terminal_focus = true;
                } else if let Some(wid) = self.selected_window_id.as_deref() {
                    if let Some(w) = v.windows.iter().find(|w| w.window_id == wid) {
                        let rendered = rendered_window_block_ids(w, &host.blocks);
                        let block_valid = self
                            .focused_block_id
                            .as_deref()
                            .map(|bid| rendered.iter().any(|r| r == bid))
                            .unwrap_or(false);
                        if !block_valid {
                            let rbid = self
                                .window_focused_block
                                .get(&(hid.clone(), sid.clone(), wid.to_string()))
                                .map(String::as_str);
                            self.focused_block_id = pick_rendered_window_block(w, &host.blocks, rbid);
                            self.pending_terminal_focus = true;
                        }
                    }
                }
            }
            self.record_selection_memory();
            return;
        }

        // Prefer another session on the same host before jumping to a different host.
        let preferred_host = self.selected_host_id.clone();
        let host_iter = self
            .snapshots
            .iter()
            .filter(|h| preferred_host.as_deref() == Some(h.config.id.as_str()))
            .chain(
                self.snapshots
                    .iter()
                    .filter(|h| preferred_host.as_deref() != Some(h.config.id.as_str())),
            );
        for h in host_iter {
            if let Some(s) = h.sessions.first() {
                let hid = h.config.id.clone();
                let sid = s.session_id.clone();
                let remembered_wid = self
                    .session_selected_window
                    .get(&(hid.clone(), sid.clone()))
                    .map(String::as_str);
                let view = h.views.get(&sid);
                let active_win = view.and_then(|v| {
                    remembered_wid
                        .and_then(|rwid| v.windows.iter().find(|w| w.window_id == rwid))
                        .or_else(|| {
                            v.active_window_id
                                .as_deref()
                                .and_then(|aid| v.windows.iter().find(|w| w.window_id == aid))
                        })
                        .or_else(|| v.windows.first())
                });
                let wid = active_win.map(|w| w.window_id.clone());
                let bid = active_win.and_then(|w| {
                    let rbid = self
                        .window_focused_block
                        .get(&(hid.clone(), sid.clone(), w.window_id.clone()))
                        .map(String::as_str);
                    rbid.filter(|b| w.terminal_blocks().iter().any(|tb| tb.block_id == *b))
                        .map(String::from)
                        .or_else(|| {
                            w.focused_block_id
                                .as_deref()
                                .filter(|b| w.terminal_blocks().iter().any(|tb| tb.block_id == *b))
                                .map(String::from)
                        })
                        .or_else(|| representative_block(w, &h.blocks))
                });
                self.selected_host_id = Some(hid);
                self.selected_session_id = Some(sid);
                self.selected_window_id = wid;
                self.focused_block_id = bid;
                self.pending_terminal_focus = true;
                self.record_selection_memory();
                self.own_active_window_blocks();
                return;
            }
        }
        self.selected_session_id = None;
        self.selected_window_id = None;
        self.focused_block_id = None;
    }

    pub(super) fn invalidate_window_terminal_sizes(
        &mut self,
        host_id: &str,
        session_id: &str,
        window_id: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        let block_ids: Vec<String> = self
            .snapshots
            .iter()
            .find(|h| h.config.id == host_id)
            .and_then(|h| h.views.get(session_id))
            .and_then(|v| {
                window_id
                    .and_then(|wid| v.windows.iter().find(|w| w.window_id == wid))
                    .or_else(|| v.windows.first())
            })
            .map(|w| {
                w.terminal_blocks()
                    .into_iter()
                    .map(|b| b.block_id.clone())
                    .collect()
            })
            .unwrap_or_default();
        for bid in block_ids {
            if let Some(term) = self.terminals.get(&(host_id.to_string(), bid)) {
                term.update(cx, |tv, cx| {
                    tv.invalidate_size();
                    cx.notify();
                });
            }
        }
    }

    pub(super) fn select_session(&mut self, host_id: String, session_id: String, cx: &mut Context<Self>) {
        self.hovered_pane_wt_menu = None;
        self.record_selection_memory();
        self.pending_restore = None;
        self.selected_host_id = Some(host_id.clone());
        self.selected_session_id = Some(session_id.clone());
        let mut target_wid = None;
        let mut target_bid = None;
        let mut target_win_idx = None;
        let remembered_wid = self
            .session_selected_window
            .get(&(host_id.clone(), session_id.clone()))
            .cloned();
        if let Some(h) = self.snapshots.iter().find(|h| h.config.id == host_id) {
            let active_win = h.views.get(&session_id).and_then(|v| {
                remembered_wid
                    .as_deref()
                    .and_then(|rwid| v.windows.iter().enumerate().find(|(_, w)| w.window_id == rwid))
                    .or_else(|| {
                        v.active_window_id
                            .as_deref()
                            .and_then(|aid| v.windows.iter().enumerate().find(|(_, w)| w.window_id == aid))
                    })
                    .or_else(|| v.windows.first().map(|w| (0, w)))
            });
            if let Some((idx, win)) = active_win {
                let wid = win.window_id.clone();
                let remembered_bid = self
                    .window_focused_block
                    .get(&(host_id.clone(), session_id.clone(), wid.clone()))
                    .map(String::as_str);
                let bid = pick_rendered_window_block(win, &h.blocks, remembered_bid);
                target_win_idx = Some(idx);
                target_wid = Some(wid);
                target_bid = bid;
                for blk in win.terminal_blocks() {
                    self.backend.mark_seen(&host_id, &blk.block_id);
                    self.backend.send(HostCommand::OwnBlock {
                        host_id: host_id.clone(),
                        session_id: session_id.clone(),
                        block_id: blk.block_id.clone(),
                    });
                }
            }
        }
        self.selected_window_id = target_wid.clone();
        self.focused_block_id = target_bid.clone();
        if let Some(idx) = target_win_idx {
            self.tab_scroll_handle.scroll_to_item(idx);
        }
        if let Some(ref bid) = target_bid {
            self.backend.send(HostCommand::FocusBlock {
                host_id: host_id.clone(),
                session_id: session_id.clone(),
                block_id: bid.clone(),
            });
        } else if let Some(ref wid) = target_wid {
            self.backend.send(HostCommand::FocusWindow {
                host_id: host_id.clone(),
                session_id: session_id.clone(),
                window_id: wid.clone(),
            });
        }
        self.pending_terminal_focus = true;
        self.persist_last_selection();
        self.invalidate_window_terminal_sizes(&host_id, &session_id, target_wid.as_deref(), cx);
        cx.notify();
    }

    pub(super) fn select_window(&mut self, window_id: String, cx: &mut Context<Self>) {
        self.record_selection_memory();
        self.pending_restore = None;
        self.selected_window_id = Some(window_id.clone());
        self.pending_terminal_focus = true;
        if let (Some(hid), Some(sid)) = (self.selected_host_id.clone(), self.selected_session_id.clone()) {
            let remembered_bid = self
                .window_focused_block
                .get(&(hid.clone(), sid.clone(), window_id.clone()))
                .cloned();
            let mut chosen_bid = None;
            if let Some(h) = self.snapshots.iter().find(|h| h.config.id == hid) {
                if let Some(v) = h.views.get(&sid) {
                    if let Some((idx, win)) = v
                        .windows
                        .iter()
                        .enumerate()
                        .find(|(_, w)| w.window_id == window_id)
                    {
                        self.tab_scroll_handle.scroll_to_item(idx);
                        let bid = pick_rendered_window_block(
                            win,
                            &h.blocks,
                            remembered_bid.as_deref(),
                        );
                        chosen_bid = bid.clone();
                        self.focused_block_id = bid;
                        for blk in win.terminal_blocks() {
                            self.backend.mark_seen(&hid, &blk.block_id);
                            self.backend.send(HostCommand::OwnBlock {
                                host_id: hid.clone(),
                                session_id: sid.clone(),
                                block_id: blk.block_id.clone(),
                            });
                        }
                    }
                }
            }
            if let Some(ref bid) = chosen_bid {
                self.backend.send(HostCommand::FocusBlock {
                    host_id: hid.clone(),
                    session_id: sid.clone(),
                    block_id: bid.clone(),
                });
            } else {
                self.backend.send(HostCommand::FocusWindow {
                    host_id: hid.clone(),
                    session_id: sid.clone(),
                    window_id: window_id.clone(),
                });
            }
            self.persist_last_selection();
            self.invalidate_window_terminal_sizes(&hid, &sid, Some(&window_id), cx);
        }
        cx.notify();
    }

    pub(super) fn navigate_pane_cycle(&mut self, forward: bool, cx: &mut Context<Self>) {
        let (Some(hid), Some(sid)) = (
            self.selected_host_id.clone(),
            self.selected_session_id.clone(),
        ) else {
            return;
        };
        let active_win = self
            .snapshots
            .iter()
            .find(|h| h.config.id == hid)
            .and_then(|h| h.views.get(&sid))
            .and_then(|v| {
                self.selected_window_id
                    .as_deref()
                    .and_then(|wid| v.windows.iter().find(|w| w.window_id == wid))
                    .or_else(|| v.windows.first())
            })
            .cloned();
        let Some(win) = active_win else {
            return;
        };
        let cur_bid = self
            .focused_block_id
            .as_deref()
            .or(win.focused_block_id.as_deref());
        if let Some(target_bid) = cycle_window_pane(&win, cur_bid, forward) {
            if let Some(zoomed) = win.zoomed_block_id.as_deref() {
                if zoomed != target_bid {
                    self.backend.send(HostCommand::ZoomBlock {
                        host_id: hid.clone(),
                        session_id: sid.clone(),
                        block_id: zoomed.to_string(),
                    });
                }
            }
            self.focus_pane(hid, sid, win.window_id, target_bid, cx);
        }
    }

    pub(super) fn navigate_pane_direction(&mut self, dir: PaneFocusDirection, cx: &mut Context<Self>) {
        let (Some(hid), Some(sid)) = (
            self.selected_host_id.clone(),
            self.selected_session_id.clone(),
        ) else {
            return;
        };
        let active_win = self
            .snapshots
            .iter()
            .find(|h| h.config.id == hid)
            .and_then(|h| h.views.get(&sid))
            .and_then(|v| {
                self.selected_window_id
                    .as_deref()
                    .and_then(|wid| v.windows.iter().find(|w| w.window_id == wid))
                    .or_else(|| v.windows.first())
            })
            .cloned();
        let Some(win) = active_win else {
            return;
        };
        let Some(cur_bid) = self
            .focused_block_id
            .as_deref()
            .or(win.focused_block_id.as_deref())
        else {
            return;
        };
        if let Some(target_bid) = find_pane_in_direction(&win, cur_bid, dir) {
            if let Some(zoomed) = win.zoomed_block_id.as_deref() {
                if zoomed != target_bid {
                    self.backend.send(HostCommand::ZoomBlock {
                        host_id: hid.clone(),
                        session_id: sid.clone(),
                        block_id: zoomed.to_string(),
                    });
                }
            }
            self.focus_pane(hid, sid, win.window_id, target_bid, cx);
        }
    }

    pub(super) fn focus_pane(&mut self, host_id: String, session_id: String, window_id: String, block_id: String, cx: &mut Context<Self>) {
        self.hovered_pane_wt_menu = None;
        self.pending_restore = None;
        self.selected_host_id = Some(host_id.clone());
        self.selected_session_id = Some(session_id.clone());
        self.selected_window_id = Some(window_id.clone());
        self.focused_block_id = Some(block_id.clone());
        self.pending_terminal_focus = true;
        if let Some(idx) = self
            .snapshots
            .iter()
            .find(|h| h.config.id == host_id)
            .and_then(|h| h.views.get(&session_id))
            .and_then(|v| v.windows.iter().position(|w| w.window_id == window_id))
        {
            self.tab_scroll_handle.scroll_to_item(idx);
        }
        self.persist_last_selection();
        self.backend.mark_seen(&host_id, &block_id);
        self.backend.send(HostCommand::FocusBlock {
            host_id: host_id.clone(),
            session_id: session_id.clone(),
            block_id: block_id.clone(),
        });
        self.backend.send(HostCommand::OwnBlock {
            host_id: host_id.clone(),
            session_id,
            block_id: block_id.clone(),
        });
        if let Some(term) = self.terminals.get(&(host_id, block_id)) {
            term.update(cx, |tv, cx| {
                tv.invalidate_size();
                cx.notify();
            });
        }
        cx.notify();
    }

    pub(super) fn toggle_sidebar(&mut self, cx: &mut Context<Self>) {
        self.sidebar_open = !self.sidebar_open;
        if self.sidebar_open {
            self.session_switcher_open = false;
        }
        self.trigger_sidebar_anim();
        if !self.config.phone_mode {
            self.config.sidebar_open = self.sidebar_open;
            let _ = self.config.save();
        }
        cx.notify();
    }

    pub(super) fn toggle_phone_mode(&mut self, cx: &mut Context<Self>) {
        let next = !self.config.phone_mode;
        self.config.phone_mode = next;
        self.reset_phone_pager_interaction();
        if next {
            self.sidebar_open = false;
            self.session_switcher_open = false;
        } else {
            self.sidebar_open = self.config.sidebar_open;
        }
        let _ = self.config.save();
        if let (Some(hid), Some(sid)) = (
            self.selected_host_id.clone(),
            self.selected_session_id.clone(),
        ) {
            let wid = self.selected_window_id.clone();
            self.invalidate_window_terminal_sizes(&hid, &sid, wid.as_deref(), cx);
        }
        self.pending_terminal_focus = true;
        cx.notify();
    }

    pub(super) fn reset_phone_pager_interaction(&mut self) {
        self.phone_pager_offset_x = 0.0;
        self.phone_pager_dragging = false;
        self.phone_pager_axis_lock = None;
        self.phone_pager_pre_dx = 0.0;
        self.phone_pager_pre_dy = 0.0;
        self.phone_pager_velocity_x = 0.0;
        self.phone_pager_ignore_inertia = false;
        self.phone_pager_last_scroll_at = None;
        self.phone_pager_last_wheel_step = None;
        self.phone_pager_anim = None;
    }

    pub(super) fn phone_pager_viewport_width(&self) -> f32 {
        f32::from(self.workspace_body_bounds.get().size.width).max(320.0)
    }

    pub(super) fn current_phone_pager_offset(&self) -> (f32, Option<(String, String)>, f32) {
        if self.phone_pager_dragging {
            return (self.phone_pager_offset_x, None, 0.0);
        }
        if let Some(ref anim) = self.phone_pager_anim {
            let dur = anim.duration.as_secs_f32().max(0.001);
            let t = (anim.started_at.elapsed().as_secs_f32() / dur).clamp(0.0, 1.0);
            let eased = 1.0 - (1.0 - t).powi(5);
            let x = anim.start_offset_x * (1.0 - eased);
            return (x, anim.outgoing_pane.clone(), anim.outgoing_side);
        }
        (0.0, None, 0.0)
    }

    /// Flat ordered list of `(window_id, block_id)` across all tabs in a session,
    /// matching mobile's `orderedPanes` sequence for bottom-frame display and swipe navigation.
    pub(super) fn ordered_session_panes(
        host: &HostSnapshot,
        windows: &[WindowView],
    ) -> Vec<(String, String)> {
        let mut out = Vec::new();
        for w in windows {
            let mut in_win = Vec::new();
            if let Some(layout) = w.tiled_layout() {
                for (bid, _) in layout.leaves() {
                    if !in_win.contains(&bid) {
                        in_win.push(bid);
                    }
                }
            }
            for layer in w.floating_layers() {
                if let Some(ref layout) = layer.layout {
                    for (bid, _) in layout.leaves() {
                        if !in_win.contains(&bid) {
                            in_win.push(bid);
                        }
                    }
                } else if let Some(b) = layer.blocks.first() {
                    if !in_win.contains(&b.block_id) {
                        in_win.push(b.block_id.clone());
                    }
                }
            }
            if in_win.is_empty() {
                if let Some(bid) = representative_block(w, &host.blocks) {
                    in_win.push(bid);
                }
            }
            for bid in in_win {
                out.push((w.window_id.clone(), bid));
            }
        }
        out
    }

    fn active_session_ordered_panes(&self) -> Option<(String, String, Vec<(String, String)>, usize)> {
        let hid = self.selected_host_id.clone()?;
        let sid = self.selected_session_id.clone()?;
        let ordered = self
            .snapshots
            .iter()
            .find(|h| h.config.id == hid)
            .and_then(|h| {
                h.views
                    .get(&sid)
                    .map(|v| Self::ordered_session_panes(h, &v.windows))
            })
            .unwrap_or_default();
        if ordered.is_empty() {
            return None;
        }
        let cur_idx = self
            .focused_block_id
            .as_deref()
            .and_then(|bid| ordered.iter().position(|(_, b)| b == bid))
            .or_else(|| {
                self.selected_window_id
                    .as_deref()
                    .and_then(|wid| ordered.iter().position(|(w, _)| w == wid))
            })
            .unwrap_or(0);
        Some((hid, sid, ordered, cur_idx))
    }

    /// Switch panes in Phone Mode with a full-width mobile-style horizontal page slide animation
    /// (outgoing pane slides out while incoming pane slides in across the viewport).
    pub(super) fn switch_phone_pane_animated(
        &mut self,
        host_id: String,
        session_id: String,
        target_wid: String,
        target_bid: String,
        cx: &mut Context<Self>,
    ) {
        self.phone_pager_dragging = false;
        self.phone_pager_offset_x = 0.0;
        self.phone_pager_axis_lock = None;
        self.phone_pager_velocity_x = 0.0;

        if self.config.phone_mode {
            if let Some((cur_hid, cur_sid, ordered, old_idx)) = self.active_session_ordered_panes() {
                if cur_hid == host_id && cur_sid == session_id {
                    if let Some(new_idx) = ordered
                        .iter()
                        .position(|(w, b)| *w == target_wid && *b == target_bid)
                        .or_else(|| ordered.iter().position(|(_, b)| *b == target_bid))
                    {
                        if new_idx != old_idx {
                            let old_pane = ordered.get(old_idx).cloned();
                            let dir: f32 = if new_idx > old_idx { 1.0 } else { -1.0 };
                            let stride = self.phone_pager_viewport_width() + PHONE_PAGER_GAP;
                            self.phone_pager_anim = Some(PhonePagerAnim {
                                outgoing_pane: old_pane,
                                outgoing_side: -dir,
                                start_offset_x: dir * stride,
                                started_at: std::time::Instant::now(),
                                duration: Duration::from_millis(260),
                            });
                        } else {
                            self.phone_pager_anim = None;
                        }
                    }
                }
            }
        }
        self.focus_pane(host_id, session_id, target_wid, target_bid, cx);
    }

    pub(super) fn step_phone_pane(&mut self, delta: isize, cx: &mut Context<Self>) {
        if delta == 0 {
            return;
        }
        let Some((hid, sid, ordered, cur_idx)) = self.active_session_ordered_panes() else {
            return;
        };
        if ordered.len() <= 1 {
            return;
        }
        let next_idx = (cur_idx as isize + delta).clamp(0, ordered.len() as isize - 1) as usize;
        if next_idx == cur_idx {
            return;
        }
        let (target_wid, target_bid) = ordered[next_idx].clone();
        self.switch_phone_pane_animated(hid, sid, target_wid, target_bid, cx);
    }

    fn finish_phone_pager_drag(&mut self, cancelled: bool, cx: &mut Context<Self>) {
        let offset = self.phone_pager_offset_x;
        let vel = self.phone_pager_velocity_x;
        self.phone_pager_dragging = false;
        self.phone_pager_offset_x = 0.0;
        self.phone_pager_velocity_x = 0.0;

        let Some((hid, sid, ordered, cur_idx)) = self.active_session_ordered_panes() else {
            self.phone_pager_anim = None;
            cx.notify();
            return;
        };

        let w = self.phone_pager_viewport_width();
        let stride = w + PHONE_PAGER_GAP;
        let commit_delta: isize = if cancelled {
            0
        } else if offset < 0.0
            && cur_idx + 1 < ordered.len()
            && (offset <= -w * 0.16 || (offset <= -16.0 && vel <= -3.5))
        {
            1
        } else if offset > 0.0
            && cur_idx > 0
            && (offset >= w * 0.16 || (offset >= 16.0 && vel >= 3.5))
        {
            -1
        } else {
            0
        };

        if commit_delta != 0 {
            let old_pane = ordered.get(cur_idx).cloned();
            let target_idx = (cur_idx as isize + commit_delta) as usize;
            let (target_wid, target_bid) = ordered[target_idx].clone();
            let dir = commit_delta as f32;
            let start_x = offset + dir * stride;
            let frac = (start_x.abs() / stride).clamp(0.15, 1.0);
            let dur_ms = (150.0 + 110.0 * frac) as u64;
            self.phone_pager_anim = Some(PhonePagerAnim {
                outgoing_pane: old_pane,
                outgoing_side: -dir,
                start_offset_x: start_x,
                started_at: std::time::Instant::now(),
                duration: Duration::from_millis(dur_ms),
            });
            self.focus_pane(hid, sid, target_wid, target_bid, cx);
        } else if offset.abs() > 0.5 {
            let (neighbor, side) = if offset < -0.5 {
                (ordered.get(cur_idx + 1).cloned(), 1.0)
            } else if offset > 0.5 && cur_idx > 0 {
                (ordered.get(cur_idx - 1).cloned(), -1.0)
            } else {
                (None, 0.0)
            };
            self.phone_pager_anim = Some(PhonePagerAnim {
                outgoing_pane: neighbor,
                outgoing_side: side,
                start_offset_x: offset,
                started_at: std::time::Instant::now(),
                duration: Duration::from_millis(200),
            });
            cx.notify();
        } else {
            self.phone_pager_anim = None;
            cx.notify();
        }
    }

    pub(super) fn handle_phone_mode_scroll(
        &mut self,
        ev: &ScrollEvent,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.config.phone_mode {
            return false;
        }
        let now = std::time::Instant::now();

        // Discrete mouse wheel (or Shift + vertical wheel): trigger crisp 2-pane page slide.
        if let ScrollDelta::Lines(pt) = ev.delta {
            let eff_dx = if ev.modifiers.shift && pt.x.abs() < 0.05 && pt.y.abs() > 0.05 {
                pt.y
            } else {
                pt.x
            };
            if eff_dx.abs() < 0.05 || (!ev.modifiers.shift && pt.x.abs() <= pt.y.abs() * 1.2) {
                return false;
            }
            if let Some(last) = self.phone_pager_last_wheel_step {
                if now.duration_since(last) < Duration::from_millis(260) {
                    return true;
                }
            }
            self.phone_pager_last_wheel_step = Some(now);
            self.step_phone_pane(if eff_dx < 0.0 { 1 } else { -1 }, cx);
            return true;
        }

        // Continuous trackpad gesture (ScrollDelta::Pixels): 1:1 follow-finger horizontal pager.
        let ScrollDelta::Pixels(pt) = ev.delta else {
            return false;
        };
        let raw_dx = f32::from(pt.x);
        let raw_dy = f32::from(pt.y);

        match ev.touch_phase {
            TouchPhase::Started => {
                // Fresh physical touch on trackpad: immediately clear post-lift inertia guard.
                self.phone_pager_ignore_inertia = false;
                self.phone_pager_axis_lock = None;
                self.phone_pager_pre_dx = 0.0;
                self.phone_pager_pre_dy = 0.0;
                self.phone_pager_velocity_x = 0.0;
                self.phone_pager_last_scroll_at = Some(now);
                // If Started carries an initial horizontal delta, seed pre_dx cleanly.
                if raw_dx.abs() > 0.01 || raw_dy.abs() > 0.01 {
                    self.phone_pager_pre_dx += raw_dx;
                    self.phone_pager_pre_dy += raw_dy;
                }
                return false;
            }
            TouchPhase::Ended | TouchPhase::Cancelled => {
                let was_dragging = self.phone_pager_dragging;
                self.phone_pager_axis_lock = None;
                self.phone_pager_pre_dx = 0.0;
                self.phone_pager_pre_dy = 0.0;
                if was_dragging {
                    self.finish_phone_pager_drag(matches!(ev.touch_phase, TouchPhase::Cancelled), cx);
                    self.phone_pager_ignore_inertia = true;
                    self.phone_pager_last_scroll_at = Some(now);
                    return true;
                }
                return false;
            }
            TouchPhase::Moved => {}
        }

        // Swallow post-lift macOS trackpad momentum events so a single flick never double-skips.
        if self.phone_pager_ignore_inertia {
            let expired = self
                .phone_pager_last_scroll_at
                .is_none_or(|ts| now.duration_since(ts) > Duration::from_millis(320));
            if expired {
                self.phone_pager_ignore_inertia = false;
            } else {
                self.phone_pager_last_scroll_at = Some(now);
                return raw_dx.abs() > raw_dy.abs() * 1.15;
            }
        }
        self.phone_pager_last_scroll_at = Some(now);

        // Shift + vertical smooth scroll on mice/trackpads -> discrete page step.
        if ev.modifiers.shift && raw_dx.abs() < 0.5 && raw_dy.abs() > 0.5 {
            if let Some(last) = self.phone_pager_last_wheel_step {
                if now.duration_since(last) < Duration::from_millis(260) {
                    return true;
                }
            }
            self.phone_pager_last_wheel_step = Some(now);
            self.step_phone_pane(if raw_dy < 0.0 { 1 } else { -1 }, cx);
            return true;
        }

        if self.phone_pager_axis_lock == Some(PhoneSwipeAxis::Vertical) {
            return false;
        }

        if self.phone_pager_axis_lock.is_none() {
            self.phone_pager_pre_dx += raw_dx;
            self.phone_pager_pre_dy += raw_dy;
            if self.phone_pager_pre_dx.abs() + self.phone_pager_pre_dy.abs() < 3.5 {
                return false;
            }
            if self.phone_pager_pre_dx.abs() > self.phone_pager_pre_dy.abs() * 1.15 {
                self.phone_pager_axis_lock = Some(PhoneSwipeAxis::Horizontal);
                self.phone_pager_dragging = true;
                self.phone_pager_anim = None;
                let seed = self.phone_pager_pre_dx;
                self.phone_pager_pre_dx = 0.0;
                self.phone_pager_pre_dy = 0.0;
                self.apply_phone_pager_drag_delta(seed);
                self.phone_pager_velocity_x = raw_dx;
                cx.notify();
                return true;
            } else {
                self.phone_pager_axis_lock = Some(PhoneSwipeAxis::Vertical);
                return false;
            }
        }

        // Locked horizontal: follow fingers 1:1 with native edge rubber-banding.
        self.apply_phone_pager_drag_delta(raw_dx);
        self.phone_pager_velocity_x = self.phone_pager_velocity_x * 0.35 + raw_dx * 0.65;
        cx.notify();
        true
    }

    fn apply_phone_pager_drag_delta(&mut self, dx: f32) {
        let (cur_idx, total) = self
            .active_session_ordered_panes()
            .map(|(_, _, ord, idx)| (idx, ord.len()))
            .unwrap_or((0, 0));
        let stride = self.phone_pager_viewport_width() + PHONE_PAGER_GAP;
        let at_left_edge = cur_idx == 0 && (self.phone_pager_offset_x + dx) > 0.0;
        let at_right_edge = cur_idx + 1 >= total && (self.phone_pager_offset_x + dx) < 0.0;
        let eff_dx = if at_left_edge || at_right_edge {
            dx * 0.25
        } else {
            dx
        };
        let max_pull = if at_left_edge || at_right_edge {
            stride * 0.28
        } else {
            stride
        };
        self.phone_pager_offset_x = (self.phone_pager_offset_x + eff_dx).clamp(-max_pull, max_pull);
    }

    pub(super) fn apply_resolved_theme(&mut self, cx: &mut Context<Self>) {
        let resolved = Theme::resolve(
            &self.config.appearance,
            &self.config.light_theme,
            &self.config.dark_theme,
            self.system_dark,
        );
        self.theme = resolved;
        self.sidebar_filter_input.update(cx, |inp, cx| {
            inp.theme = resolved;
            cx.notify();
        });
        self.update_proxy_input.update(cx, |inp, cx| {
            inp.theme = resolved;
            cx.notify();
        });
        if let Some(ref dlg) = self.rename_dialog {
            dlg.input.update(cx, |inp, cx| {
                inp.theme = resolved;
                cx.notify();
            });
        }
        if let Some(ref s) = self.terminal_search {
            s.input.update(cx, |inp, cx| {
                inp.theme = resolved;
                cx.notify();
            });
        }
        if let Some(WorktreeModalState::Create {
            ref branch_input,
            ref path_input,
            ..
        }) = self.worktree_modal
        {
            for inp in [branch_input, path_input] {
                inp.update(cx, |v, cx| {
                    v.theme = resolved;
                    cx.notify();
                });
            }
        }
        if let Some(ref form) = self.host_form {
            for inp in [&form.label, &form.address, &form.backup_address, &form.password] {
                inp.update(cx, |v, cx| {
                    v.theme = resolved;
                    cx.notify();
                });
            }
            for hop in &form.hops {
                hop.host.update(cx, |v, cx| {
                    v.theme = resolved;
                    cx.notify();
                });
                hop.password.update(cx, |v, cx| {
                    v.theme = resolved;
                    cx.notify();
                });
            }
        }
        self.backend.set_terminal_theme(resolved.terminal_spec());
        self.own_active_window_blocks();
        self.refresh_from_backend(cx);
    }

    pub(super) fn select_appearance(&mut self, mode: &str, cx: &mut Context<Self>) {
        self.config.appearance = mode.to_string();
        let _ = self.config.save();
        self.apply_resolved_theme(cx);
    }

    pub(super) fn select_light_theme(&mut self, theme: Theme, cx: &mut Context<Self>) {
        self.config.light_theme = theme.id.to_string();
        let _ = self.config.save();
        self.apply_resolved_theme(cx);
    }

    pub(super) fn select_dark_theme(&mut self, theme: Theme, cx: &mut Context<Self>) {
        self.config.dark_theme = theme.id.to_string();
        let _ = self.config.save();
        self.apply_resolved_theme(cx);
    }

    pub(super) fn select_app_icon(&mut self, style: AppIconStyle, cx: &mut Context<Self>) {
        if self.config.app_icon == style {
            return;
        }
        self.config.app_icon = style;
        let _ = self.config.save();
        crate::app_icon::apply_app_icon(style, true);
        cx.notify();
    }

    pub(super) fn lang(&self) -> Lang {
        Lang::resolve(&self.config.language)
    }

    pub(super) fn shortcut_hint(&self, action: AppAction) -> Option<String> {
        self.config
            .shortcut_for(action)
            .map(|sc| sc.display_caps().join(""))
    }

    pub(super) fn select_language(&mut self, lang_code: &str, cx: &mut Context<Self>) {
        self.config.language = lang_code.to_string();
        let _ = self.config.save();
        self.sync_sidebar_filter_placeholder(cx);
        menu::apply_menus(self.lang(), cx);
        self.refresh_from_backend(cx);
    }

    pub(super) fn sync_sidebar_filter_placeholder(&mut self, cx: &mut Context<Self>) {
        let lang = self.lang();
        let placeholder: SharedString = match self.pinned_sidebar_panel {
            Some(PinnedSidebarPanel::Waiting) => lang.pick("Filter activity", "过滤状态").into(),
            Some(PinnedSidebarPanel::Git) => lang.pick("Filter repos", "过滤工程").into(),
            None => lang.pick("Filter", "过滤").into(),
        };
        self.sidebar_filter_input.update(cx, |inp, cx| {
            inp.placeholder = placeholder;
            cx.notify();
        });
    }

    pub(super) fn pin_sidebar_panel(
        &mut self,
        panel: PinnedSidebarPanel,
        initial_query: String,
        cx: &mut Context<Self>,
    ) {
        self.pinned_sidebar_panel = Some(panel);
        self.waiting_open = false;
        self.git_popover_open = false;
        self.session_switcher_open = false;
        self.hovered_pane_wt_menu = None;
        if !self.sidebar_open {
            self.sidebar_open = true;
            self.trigger_sidebar_anim();
            self.config.sidebar_open = true;
            let _ = self.config.save();
        }
        if !initial_query.trim().is_empty() {
            self.sidebar_filter_query = initial_query.clone();
            self.sidebar_filter_input
                .update(cx, |inp, cx| inp.set_text(initial_query, cx));
        }
        self.sync_sidebar_filter_placeholder(cx);
        if panel == PinnedSidebarPanel::Git {
            self.refresh_active_pane_worktrees();
        }
        cx.notify();
    }

    pub(super) fn unpin_sidebar_panel(&mut self, cx: &mut Context<Self>) {
        if self.pinned_sidebar_panel.take().is_some() {
            self.sync_sidebar_filter_placeholder(cx);
            cx.notify();
        }
    }

    pub(super) fn refresh_active_pane_worktrees(&self) {
        if let (Some(hid), Some(bid)) = (
            self.selected_host_id.as_deref(),
            self.focused_block_id.as_deref(),
        ) {
            if let Some(pwd) = self
                .snapshots
                .iter()
                .find(|h| h.config.id == hid)
                .and_then(|h| h.blocks.get(bid))
                .and_then(|m| m.pwd.clone())
            {
                self.backend.send(HostCommand::RefreshWorktrees {
                    host_id: hid.to_string(),
                    cwd: pwd,
                });
            }
        }
    }

    pub(super) fn clear_sidebar_filter(&mut self, cx: &mut Context<Self>) {
        self.sidebar_filter_query.clear();
        self.sidebar_filter_input
            .update(cx, |inp, cx| inp.set_text(String::new(), cx));
        cx.notify();
    }

    pub(super) fn expand_host(&mut self, host_id: String, cx: &mut Context<Self>) {
        let was_hidden = self.collapsed_hosts.remove(&host_id) | self.collapsing_hosts.remove(&host_id);
        if was_hidden {
            let gen = self.host_expand_gen.entry(host_id).or_insert(0);
            *gen = gen.wrapping_add(1);
            cx.notify();
        }
    }

    pub(super) fn toggle_host_collapsed(&mut self, host_id: String, cx: &mut Context<Self>) {
        if self.collapsed_hosts.contains(&host_id) || self.collapsing_hosts.contains(&host_id) {
            self.expand_host(host_id, cx);
        } else {
            self.collapsing_hosts.insert(host_id.clone());
            cx.notify();
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(Duration::from_millis(190)).await;
                let _ = this.update(cx, |v, cx| {
                    if v.collapsing_hosts.remove(&host_id) {
                        v.collapsed_hosts.insert(host_id);
                        cx.notify();
                    }
                });
            })
            .detach();
        }
    }

    pub(super) fn open_about_modal(&mut self, cx: &mut Context<Self>) {
        self.context_menu = None;
        self.waiting_open = false;
        self.git_popover_open = false;
        self.session_switcher_open = false;
        self.action_menu_open = false;
        self.settings_open = None;
        self.add_host_popup = None;
        self.rename_dialog = None;
        self.about_open = true;
        self.recent_updates_open = false;
        cx.notify();
    }

    pub(super) fn open_recent_updates(&mut self, cx: &mut Context<Self>) {
        self.context_menu = None;
        self.waiting_open = false;
        self.git_popover_open = false;
        self.session_switcher_open = false;
        self.action_menu_open = false;
        self.add_host_popup = None;
        self.rename_dialog = None;
        self.about_open = false;
        self.recent_updates_open = true;
        if self.recent_updates.is_empty() && !self.recent_updates_loading {
            self.refresh_recent_updates(cx);
        } else {
            cx.notify();
        }
    }

    pub(super) fn refresh_recent_updates(&mut self, cx: &mut Context<Self>) {
        if self.recent_updates_loading {
            return;
        }
        self.recent_updates_loading = true;
        self.recent_updates_error = None;
        cx.notify();
        let repo = self.config.update_repo.clone();
        let token = self.config.github_token.clone();
        let ignore_tls = self.config.update_ignore_tls_errors;
        let proxy = self.config.update_proxy.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    fetch_recent_releases(&repo, token.as_deref(), ignore_tls, proxy.as_deref(), 12)
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.recent_updates_loading = false;
                match result {
                    Ok(list) => {
                        view.recent_updates = list;
                        view.recent_updates_error = None;
                    }
                    Err(err) => {
                        view.recent_updates_error = Some(err.to_string());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn open_check_for_updates(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.about_open = false;
        self.context_menu = None;
        self.open_settings(SettingsTab::General, window, cx);
        self.check_for_updates(false, cx);
    }

    pub(super) fn render_dino_menu_button(
        &self,
        id: &'static str,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let t = self.theme;
        let lang = self.lang();
        let menu_open = matches!(
            self.context_menu.as_ref().map(|m| &m.kind),
            Some(ContextMenuKind::AppMenu)
        );
        let has_update = matches!(
            self.update_status,
            UpdateStatus::Available(_) | UpdateStatus::Downloaded(_)
        );
        div()
            .id(id)
            .relative()
            .w(px(26.0))
            .h(px(26.0))
            .rounded(px(7.0))
            .flex()
            .items_center()
            .justify_center()
            .when(menu_open, |el| el.bg(rgb(t.sidebar_active)))
            .cursor_pointer()
            .hover(move |s| s.bg(rgb(t.sidebar_hover)))
            .tooltip(hover_tooltip(lang.pick("Retty Menu", "Retty 菜单"), None, t))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(|this, _, _, cx| {
                if matches!(
                    this.context_menu.as_ref().map(|m| &m.kind),
                    Some(ContextMenuKind::AppMenu)
                ) {
                    this.context_menu = None;
                    cx.notify();
                } else {
                    this.open_context_menu(
                        point(px(10.0), px(40.0)),
                        ContextMenuKind::AppMenu,
                        cx,
                    );
                }
            }))
            .child(retty_dino_icon(20.0))
            .when(has_update, |el| {
                el.child(
                    div()
                        .absolute()
                        .top(px(2.5))
                        .right(px(2.5))
                        .w(px(5.5))
                        .h(px(5.5))
                        .rounded(px(999.0))
                        .bg(rgb(t.accent)),
                )
            })
    }

    pub(super) fn open_context_menu(&mut self, position: Point<Pixels>, kind: ContextMenuKind, cx: &mut Context<Self>) {
        self.hovered_pane_wt_menu = None;
        self.waiting_open = false;
        self.git_popover_open = false;
        self.session_switcher_open = false;
        self.action_menu_open = false;
        self.context_menu = Some(ContextMenuState { position, kind });
        cx.notify();
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn hover_pane_wt_trigger(
        &mut self,
        host_id: String,
        session_id: String,
        block_id: String,
        repo_root: String,
        active_wt_norm: String,
        anchor: Point<Pixels>,
        hovered: bool,
        cx: &mut Context<Self>,
    ) {
        if self.context_menu.is_some()
            || self.worktree_modal.is_some()
            || self.rename_dialog.is_some()
            || self.settings_open.is_some()
            || self.about_open
            || self.recent_updates_open
            || self.action_menu_open
            || self.waiting_open
            || self.git_popover_open
            || self.session_switcher_open
            || self.floating_drag.is_some()
            || self.split_drag.is_some()
        {
            return;
        }
        if hovered {
            self.pane_wt_hover_seq = self.pane_wt_hover_seq.wrapping_add(1);
            let gen = self.pane_wt_hover_seq;
            if let Some(ref mut st) = self.hovered_pane_wt_menu {
                if st.host_id == host_id && st.block_id == block_id && st.repo_root == repo_root {
                    st.over_trigger = true;
                    st.active_wt_norm = active_wt_norm;
                    st.anchor = anchor;
                    st.close_gen = gen;
                    cx.notify();
                    return;
                }
            }
            self.hovered_pane_wt_menu = Some(PaneWorktreeHoverState {
                host_id,
                session_id,
                block_id,
                repo_root,
                active_wt_norm,
                anchor,
                over_trigger: true,
                over_menu: false,
                close_gen: gen,
            });
            cx.notify();
        } else if let Some(ref mut st) = self.hovered_pane_wt_menu {
            if st.host_id == host_id && st.block_id == block_id && st.repo_root == repo_root {
                st.over_trigger = false;
                if !st.over_menu {
                    self.pane_wt_hover_seq = self.pane_wt_hover_seq.wrapping_add(1);
                    let gen = self.pane_wt_hover_seq;
                    st.close_gen = gen;
                    self.schedule_close_pane_wt_menu(gen, cx);
                }
            }
        }
    }

    pub(super) fn hover_pane_wt_menu(&mut self, hovered: bool, cx: &mut Context<Self>) {
        if let Some(ref mut st) = self.hovered_pane_wt_menu {
            st.over_menu = hovered;
            self.pane_wt_hover_seq = self.pane_wt_hover_seq.wrapping_add(1);
            let gen = self.pane_wt_hover_seq;
            st.close_gen = gen;
            if !hovered && !st.over_trigger {
                self.schedule_close_pane_wt_menu(gen, cx);
            }
        }
    }

    pub(super) fn copy_pane_path(
        &mut self,
        host_id: &str,
        block_id: &str,
        path: String,
        cx: &mut Context<Self>,
    ) {
        if path.trim().is_empty() {
            return;
        }
        cx.write_to_clipboard(ClipboardItem::new_string(path));
        self.copied_pane_path_gen = self.copied_pane_path_gen.wrapping_add(1);
        let expected = self.copied_pane_path_gen;
        self.copied_pane_path = Some((host_id.to_string(), block_id.to_string()));
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(1300))
                .await;
            let _ = this.update(cx, |v, cx| {
                if v.copied_pane_path_gen == expected {
                    v.copied_pane_path = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(super) fn copy_focused_pane_path(&mut self, cx: &mut Context<Self>) {
        let Some(hid) = self.selected_host_id.clone() else {
            return;
        };
        let Some(bid) = self.focused_block_id.clone() else {
            return;
        };
        let Some(host) = self.snapshots.iter().find(|h| h.config.id == hid) else {
            return;
        };
        let meta = host.blocks.get(&bid);
        let raw_path = meta
            .and_then(|m| m.pwd.as_deref())
            .and_then(crate::state::host::normalize_pwd_path)
            .or_else(|| split_block_title_parts(None, meta).1);
        if let Some(path) = raw_path {
            self.copy_pane_path(&hid, &bid, path, cx);
        }
    }

    pub(super) fn schedule_close_pane_wt_menu(&self, expected_gen: u64, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(240))
                .await;
            let _ = this.update(cx, |v, cx| {
                if let Some(ref st) = v.hovered_pane_wt_menu {
                    if !st.over_trigger && !st.over_menu && st.close_gen == expected_gen {
                        v.hovered_pane_wt_menu = None;
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    pub(super) fn open_rename_dialog(
        &mut self,
        target: RenameTarget,
        initial: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.context_menu = None;
        self.waiting_open = false;
        self.git_popover_open = false;
        self.session_switcher_open = false;
        self.action_menu_open = false;
        let lang = self.lang();
        let placeholder: SharedString = match target {
            RenameTarget::Session { .. } => lang.pick("Session name (empty = default)", "会话名称（留空恢复默认）").into(),
            RenameTarget::Window { .. } => lang.pick("Tab name (empty = auto)", "标签页名称（留空恢复自动）").into(),
            RenameTarget::Block { .. } => lang.pick("Pane name (empty = auto)", "窗格名称（留空恢复自动）").into(),
        };
        let theme = self.theme;
        let workspace = cx.entity().downgrade();
        let ws_cancel = workspace.clone();
        let target_submit = target.clone();
        let input_entity = cx.new(|cx| {
            let mut inp = TextInputView::new_input(
                "rename-input-box",
                initial,
                placeholder,
                theme,
                true,
                cx,
            );
            inp.height = 34.0;
            inp.font_size = 13.0;
            inp.on_submit = Some(Rc::new(move |val, _w, cx| {
                if let Some(ws) = workspace.upgrade() {
                    let tgt = target_submit.clone();
                    ws.update(cx, |this, cx| {
                        this.commit_rename(tgt, val, cx);
                    });
                }
            }));
            inp.on_cancel = Some(Rc::new(move |_w, cx| {
                if let Some(ws) = ws_cancel.upgrade() {
                    ws.update(cx, |this, cx| {
                        this.rename_dialog = None;
                        cx.notify();
                    });
                }
            }));
            inp
        });
        let focus = input_entity.read(cx).focus_handle.clone();
        self.rename_dialog = Some(RenameDialogState {
            target,
            input: input_entity,
        });
        window.focus(&focus, cx);
        cx.notify();
    }

    pub(super) fn commit_rename(&mut self, target: RenameTarget, label: String, cx: &mut Context<Self>) {
        self.rename_dialog = None;
        match target {
            RenameTarget::Session { host_id, session_id } => {
                self.backend.send(HostCommand::RenameSession {
                    host_id,
                    session_id,
                    label,
                });
            }
            RenameTarget::Window { host_id, session_id, window_id } => {
                self.backend.send(HostCommand::RenameWindow {
                    host_id,
                    session_id,
                    window_id,
                    label,
                });
            }
            RenameTarget::Block { host_id, session_id, block_id } => {
                self.backend.send(HostCommand::RenameBlock {
                    host_id,
                    session_id,
                    block_id,
                    label,
                });
            }
        }
        cx.notify();
    }

    pub(super) fn open_terminal_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(hid) = self.selected_host_id.clone() else {
            return;
        };
        let Some(bid) = self.focused_block_id.clone() else {
            return;
        };

        // Pre-fill from current single-line terminal selection if any, else reuse last query.
        let selected_seed = self
            .terminals
            .get(&(hid.clone(), bid.clone()))
            .and_then(|tv| tv.read(cx).selected_text_single_line());

        if let Some(ref mut cur) = self.terminal_search {
            if cur.host_id == hid && cur.block_id == bid {
                if let Some(seed) = selected_seed {
                    cur.query = seed.clone();
                    self.last_search_query = seed.clone();
                    cur.input.update(cx, |inp, cx| {
                        inp.text = seed.clone();
                        inp.select_all();
                        cx.notify();
                    });
                    if let Some(st) = self.backend.terminal_state(&hid, &bid) {
                        st.search_set(&seed);
                    }
                } else {
                    cur.input.update(cx, |inp, cx| {
                        inp.select_all();
                        cx.notify();
                    });
                }
                let focus = cur.input.read(cx).focus_handle.clone();
                window.focus(&focus, cx);
                cx.notify();
                return;
            }
            // Clear search highlights on previous pane before switching panes
            if let Some(prev_st) = self.backend.terminal_state(&cur.host_id, &cur.block_id) {
                prev_st.search_set("");
            }
        }

        let initial = selected_seed.unwrap_or_else(|| self.last_search_query.clone());
        let lang = self.lang();
        let placeholder = lang.pick("Find in terminal…", "在终端中搜索…");
        let theme = self.theme;
        let ws_weak = cx.entity().downgrade();
        let hid_change = hid.clone();
        let bid_change = bid.clone();
        let ws_next = ws_weak.clone();
        let ws_prev = ws_weak.clone();
        let ws_cancel = ws_weak.clone();

        let input_entity = cx.new(|cx| {
            let mut inp = TextInputView::new_input(
                "term-search-input",
                initial.clone(),
                placeholder,
                theme,
                true,
                cx,
            );
            inp.height = 24.0;
            inp.font_size = 12.0;
            inp.on_change = Some(Rc::new(move |val, _, cx| {
                if let Some(ws) = ws_weak.upgrade() {
                    ws.update(cx, |this, cx| {
                        this.last_search_query = val.clone();
                        if let Some(ref mut s) = this.terminal_search {
                            s.query = val.clone();
                        }
                        if let Some(st) = this.backend.terminal_state(&hid_change, &bid_change) {
                            st.search_set(&val);
                        }
                        cx.notify();
                    });
                }
            }));
            inp.on_submit = Some(Rc::new(move |_, _, cx| {
                if let Some(ws) = ws_next.upgrade() {
                    ws.update(cx, |this, cx| {
                        this.step_terminal_search(true, cx);
                    });
                }
            }));
            inp.on_shift_submit = Some(Rc::new(move |_, _, cx| {
                if let Some(ws) = ws_prev.upgrade() {
                    ws.update(cx, |this, cx| {
                        this.step_terminal_search(false, cx);
                    });
                }
            }));
            inp.on_cancel = Some(Rc::new(move |_, cx| {
                if let Some(ws) = ws_cancel.upgrade() {
                    ws.update(cx, |this, cx| {
                        this.close_terminal_search(cx);
                    });
                }
            }));
            inp
        });

        if !initial.is_empty() {
            if let Some(st) = self.backend.terminal_state(&hid, &bid) {
                st.search_set(&initial);
            }
        }
        let focus = input_entity.read(cx).focus_handle.clone();
        self.terminal_search = Some(TerminalSearchState {
            host_id: hid,
            block_id: bid,
            query: initial,
            input: input_entity,
        });
        window.focus(&focus, cx);
        cx.notify();
    }

    pub(super) fn close_terminal_search(&mut self, cx: &mut Context<Self>) {
        if let Some(cur) = self.terminal_search.take() {
            if let Some(st) = self.backend.terminal_state(&cur.host_id, &cur.block_id) {
                st.search_set("");
            }
            self.pending_terminal_focus = true;
            cx.notify();
        }
    }

    pub(super) fn step_terminal_search(&mut self, next: bool, cx: &mut Context<Self>) {
        if let Some(ref cur) = self.terminal_search {
            if !cur.query.is_empty() {
                if let Some(st) = self.backend.terminal_state(&cur.host_id, &cur.block_id) {
                    st.search_step(next);
                    cx.notify();
                }
            }
        }
    }

    pub(super) fn open_create_worktree_modal(
        &mut self,
        host_id: String,
        session_id: String,
        repo_root: String,
        repo_name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.hovered_pane_wt_menu = None;
        self.context_menu = None;
        let lang = self.lang();
        let theme = self.theme;
        let initial_path = crate::git::suggest_worktree_path(&repo_root, "");
        let ws_weak = cx.entity().downgrade();
        let root_for_suggest = repo_root.clone();

        let ws_path_change = ws_weak.clone();
        let ws_path_submit = ws_weak.clone();
        let ws_path_cancel = ws_weak.clone();
        let ws_path_tab = ws_weak.clone();
        let path_input = cx.new(|cx| {
            let mut inp = TextInputView::new_input(
                "wt-create-path",
                initial_path,
                lang.pick("Target directory path", "目标目录路径"),
                theme,
                false,
                cx,
            );
            inp.on_change = Some(Rc::new(move |_, _, cx| {
                if let Some(ws) = ws_path_change.upgrade() {
                    ws.update(cx, |this, _| {
                        if let Some(WorktreeModalState::Create {
                            ref mut path_edited_manually,
                            ref mut error,
                            ..
                        }) = this.worktree_modal
                        {
                            *path_edited_manually = true;
                            *error = None;
                        }
                    });
                }
            }));
            inp.on_submit = Some(Rc::new(move |_, _, cx| {
                if let Some(ws) = ws_path_submit.upgrade() {
                    ws.update(cx, |this, cx| this.submit_worktree_modal(cx));
                }
            }));
            inp.on_cancel = Some(Rc::new(move |_, cx| {
                if let Some(ws) = ws_path_cancel.upgrade() {
                    ws.update(cx, |this, cx| {
                        this.worktree_modal = None;
                        cx.notify();
                    });
                }
            }));
            inp.on_tab = Some(Rc::new(move |_, window, cx| {
                if let Some(ws) = ws_path_tab.upgrade() {
                    ws.update(cx, |this, cx| {
                        if let Some(WorktreeModalState::Create { ref branch_input, .. }) =
                            this.worktree_modal
                        {
                            let fh = branch_input.read(cx).focus_handle.clone();
                            window.focus(&fh, cx);
                        }
                    });
                }
            }));
            inp
        });

        let ws_branch_change = ws_weak.clone();
        let ws_branch_submit = ws_weak.clone();
        let ws_branch_cancel = ws_weak.clone();
        let path_for_tab = path_input.clone();
        let path_for_sync = path_input.clone();
        let branch_input = cx.new(|cx| {
            let mut inp = TextInputView::new_input(
                "wt-create-branch",
                String::new(),
                lang.pick("e.g. feat/my-feature", "例如 feat/my-feature"),
                theme,
                false,
                cx,
            );
            inp.on_change = Some(Rc::new(move |val, _, cx| {
                if let Some(ws) = ws_branch_change.upgrade() {
                    let root_c = root_for_suggest.clone();
                    let p_ent = path_for_sync.clone();
                    ws.update(cx, |this, cx| {
                        if let Some(WorktreeModalState::Create {
                            path_edited_manually,
                            ref mut error,
                            ..
                        }) = this.worktree_modal
                        {
                            *error = None;
                            if !path_edited_manually {
                                let suggested = crate::git::suggest_worktree_path(&root_c, &val);
                                p_ent.update(cx, |p, cx| {
                                    p.text = suggested;
                                    p.cursor = p.text.len();
                                    p.anchor = p.cursor;
                                    cx.notify();
                                });
                            }
                        }
                    });
                }
            }));
            inp.on_submit = Some(Rc::new(move |_, _, cx| {
                if let Some(ws) = ws_branch_submit.upgrade() {
                    ws.update(cx, |this, cx| this.submit_worktree_modal(cx));
                }
            }));
            inp.on_cancel = Some(Rc::new(move |_, cx| {
                if let Some(ws) = ws_branch_cancel.upgrade() {
                    ws.update(cx, |this, cx| {
                        this.worktree_modal = None;
                        cx.notify();
                    });
                }
            }));
            inp.on_tab = Some(Rc::new(move |_, window, cx| {
                let fh = path_for_tab.read(cx).focus_handle.clone();
                window.focus(&fh, cx);
            }));
            inp
        });

        let focus = branch_input.read(cx).focus_handle.clone();
        self.worktree_modal = Some(WorktreeModalState::Create {
            host_id,
            session_id,
            repo_root,
            repo_name,
            branch_input,
            path_input,
            path_edited_manually: false,
            open_in_new_tab: true,
            submitting: false,
            request_id: None,
            error: None,
        });
        window.focus(&focus, cx);
        cx.notify();
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn open_delete_worktree_modal(
        &mut self,
        host_id: String,
        session_id: String,
        repo_root: String,
        worktree_path: String,
        dir_name: String,
        branch: String,
        tab_count: usize,
        cx: &mut Context<Self>,
    ) {
        self.hovered_pane_wt_menu = None;
        self.context_menu = None;
        self.worktree_modal = Some(WorktreeModalState::Delete {
            host_id,
            session_id,
            repo_root,
            worktree_path,
            dir_name,
            branch,
            tab_count,
            force: false,
            close_tabs: tab_count > 0,
            submitting: false,
            request_id: None,
            error: None,
        });
        cx.notify();
    }

    pub(super) fn submit_worktree_modal(&mut self, cx: &mut Context<Self>) {
        let lang = self.lang();
        let req_id = self.next_worktree_req_id;
        self.next_worktree_req_id = self.next_worktree_req_id.wrapping_add(1).max(1);

        match self.worktree_modal.as_mut() {
            Some(WorktreeModalState::Create {
                host_id,
                session_id,
                repo_root,
                branch_input,
                path_input,
                open_in_new_tab,
                submitting,
                request_id,
                error,
                ..
            }) => {
                if *submitting {
                    return;
                }
                let branch = branch_input.read(cx).text.trim().to_string();
                let target_path = path_input.read(cx).text.trim().to_string();
                if branch.is_empty() {
                    *error = Some(lang.pick("Please enter a branch name.", "请输入分支名称。").to_string());
                    cx.notify();
                    return;
                }
                if target_path.is_empty() {
                    *error = Some(lang.pick("Please enter a target path.", "请输入目标目录路径。").to_string());
                    cx.notify();
                    return;
                }
                *submitting = true;
                *request_id = Some(req_id);
                *error = None;
                let hid = host_id.clone();
                let sid = session_id.clone();
                let root = repo_root.clone();
                let open_tab = *open_in_new_tab;
                if open_tab {
                    self.pending_focus_new_window = Some((hid.clone(), sid.clone()));
                }
                self.backend.send(HostCommand::CreateWorktree {
                    request_id: req_id,
                    host_id: hid,
                    session_id: sid,
                    repo_root: root,
                    branch,
                    target_path,
                    open_in_new_tab: open_tab,
                });
                cx.notify();
            }
            Some(WorktreeModalState::Delete {
                host_id,
                session_id,
                repo_root,
                worktree_path,
                force,
                close_tabs,
                submitting,
                request_id,
                error,
                ..
            }) => {
                if *submitting {
                    return;
                }
                *submitting = true;
                *request_id = Some(req_id);
                *error = None;
                self.backend.send(HostCommand::RemoveWorktree {
                    request_id: req_id,
                    host_id: host_id.clone(),
                    session_id: session_id.clone(),
                    repo_root: repo_root.clone(),
                    worktree_path: worktree_path.clone(),
                    force: *force,
                    close_tabs: *close_tabs,
                });
                cx.notify();
            }
            None => {}
        }
    }

    pub(super) fn select_font_family(&mut self, family: &str, cx: &mut Context<Self>) {
        self.config.font_family = family.to_string();
        let _ = self.config.save();
        self.refresh_from_backend(cx);
    }

    pub(super) fn step_font_size(&mut self, delta: f32, cx: &mut Context<Self>) {
        self.config.font_size = (self.config.font_size + delta).clamp(10.0, 24.0);
        let _ = self.config.save();
        self.refresh_from_backend(cx);
    }

    pub(super) fn sync_window_backdrop(&mut self, window: &Window) {
        let opacity = crate::config::clamp_window_opacity(self.config.window_opacity);
        let blur = crate::config::clamp_window_blur(self.config.window_blur);
        let desired_bg = crate::desired_window_background(opacity, blur);
        let effective_blur = if opacity >= 0.995 { 0 } else { blur };
        if self.applied_window_bg != desired_bg {
            window.set_background_appearance(desired_bg);
            self.applied_window_bg = desired_bg;
            self.applied_window_blur = None;
        }
        if self.applied_window_blur != Some(effective_blur) {
            crate::apply_native_window_blur(opacity, blur);
            self.applied_window_blur = Some(effective_blur);
        }
    }

    pub(super) fn set_window_opacity(
        &mut self,
        opacity: f32,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let clamped = crate::config::clamp_window_opacity(opacity);
        if (self.config.window_opacity - clamped).abs() < 0.001 {
            return;
        }
        self.config.window_opacity = clamped;
        let _ = self.config.save();
        self.sync_window_backdrop(window);
        cx.notify();
    }

    pub(super) fn step_window_opacity(
        &mut self,
        delta: f32,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let next = ((self.config.window_opacity + delta) * 20.0).round() / 20.0;
        self.set_window_opacity(next, window, cx);
    }

    pub(super) fn set_window_blur(
        &mut self,
        blur: u32,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let clamped = crate::config::clamp_window_blur(blur);
        if self.config.window_blur == clamped {
            return;
        }
        self.config.window_blur = clamped;
        let _ = self.config.save();
        self.sync_window_backdrop(window);
        cx.notify();
    }

    pub(super) fn step_window_blur(
        &mut self,
        delta: i32,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let cur = crate::config::clamp_window_blur(self.config.window_blur) as i32;
        let next = ((cur + delta) as f32 / 5.0).round() as i32 * 5;
        let clamped = next.clamp(
            crate::config::WINDOW_BLUR_MIN as i32,
            crate::config::WINDOW_BLUR_MAX as i32,
        ) as u32;
        self.set_window_blur(clamped, window, cx);
    }

    pub(super) fn toggle_copy_on_select(&mut self, cx: &mut Context<Self>) {
        self.config.copy_on_select = !self.config.copy_on_select;
        let mut disk = AppConfig::load();
        disk.copy_on_select = self.config.copy_on_select;
        let _ = disk.save();
        self.refresh_from_backend(cx);
    }

    pub(super) fn toggle_auto_check_updates(&mut self, cx: &mut Context<Self>) {
        self.config.auto_check_updates = !self.config.auto_check_updates;
        let mut disk = AppConfig::load();
        disk.auto_check_updates = self.config.auto_check_updates;
        let _ = disk.save();
        cx.notify();
    }

    pub(super) fn toggle_update_ignore_tls_errors(&mut self, cx: &mut Context<Self>) {
        self.config.update_ignore_tls_errors = !self.config.update_ignore_tls_errors;
        let mut disk = AppConfig::load();
        disk.update_ignore_tls_errors = self.config.update_ignore_tls_errors;
        let _ = disk.save();
        cx.notify();
    }

    pub(super) fn set_update_proxy(&mut self, raw: String, cx: &mut Context<Self>) {
        let trimmed = raw.trim().to_string();
        let next = if trimmed.is_empty() { None } else { Some(trimmed) };
        if self.config.update_proxy != next {
            self.config.update_proxy = next.clone();
            let mut disk = AppConfig::load();
            disk.update_proxy = next;
            let _ = disk.save();
            cx.notify();
        }
    }

    pub(super) fn clear_update_proxy(&mut self, cx: &mut Context<Self>) {
        self.update_proxy_input
            .update(cx, |inp, cx| inp.set_text(String::new(), cx));
        self.set_update_proxy(String::new(), cx);
    }

    pub(super) fn check_for_updates(&mut self, silent: bool, cx: &mut Context<Self>) {
        if matches!(
            self.update_status,
            UpdateStatus::Checking
                | UpdateStatus::Installing(_)
                | UpdateStatus::DownloadingOnly(_)
        ) {
            return;
        }
        if !silent {
            self.update_status = UpdateStatus::Checking;
            cx.notify();
        }
        let repo = self.config.update_repo.clone();
        let token = self.config.github_token.clone();
        let ignore_tls = self.config.update_ignore_tls_errors;
        let proxy = self.config.update_proxy.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    check_latest_release(&repo, token.as_deref(), ignore_tls, proxy.as_deref())
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                match result {
                    Ok(UpdateCheckOutcome::Available(upd)) => {
                        view.last_available_update = Some(upd.clone());
                        view.update_status = UpdateStatus::Available(upd);
                    }
                    Ok(UpdateCheckOutcome::UpToDate { latest, .. }) => {
                        view.last_available_update = None;
                        if !silent {
                            view.update_status = UpdateStatus::UpToDate { latest };
                        }
                    }
                    Err(err) => {
                        if !silent {
                            view.update_status = UpdateStatus::Error(err.to_string());
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn install_available_update(&mut self, update: ReleaseUpdate, cx: &mut Context<Self>) {
        if matches!(
            self.update_status,
            UpdateStatus::Installing(_) | UpdateStatus::DownloadingOnly(_)
        ) {
            return;
        }
        self.last_available_update = Some(update.clone());
        self.update_status = UpdateStatus::Installing(UpdateInstallStage::Downloading);
        cx.notify();
        let token = self.config.github_token.clone();
        let ignore_tls = self.config.update_ignore_tls_errors;
        let proxy = self.config.update_proxy.clone();
        let (stage_tx, stage_rx) = async_channel::unbounded::<UpdateInstallStage>();
        cx.spawn(async move |this, cx| {
            while let Ok(stage) = stage_rx.recv().await {
                if this
                    .update(cx, |view, cx| {
                        view.update_status = UpdateStatus::Installing(stage);
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let r = download_and_install(
                        &update,
                        token.as_deref(),
                        ignore_tls,
                        proxy.as_deref(),
                        |stage| {
                            let _ = stage_tx.try_send(stage);
                        },
                    );
                    drop(stage_tx);
                    r
                })
                .await;
            let _ = this.update(cx, |view, cx| match res {
                Ok(()) => {
                    cx.quit();
                }
                Err(err) => {
                    view.update_status = UpdateStatus::Error(err.to_string());
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(super) fn download_available_update_only(
        &mut self,
        update: ReleaseUpdate,
        cx: &mut Context<Self>,
    ) {
        if matches!(
            self.update_status,
            UpdateStatus::Installing(_) | UpdateStatus::DownloadingOnly(_)
        ) {
            return;
        }
        self.last_available_update = Some(update.clone());
        self.update_status = UpdateStatus::DownloadingOnly(UpdateInstallStage::Downloading);
        cx.notify();
        let token = self.config.github_token.clone();
        let ignore_tls = self.config.update_ignore_tls_errors;
        let proxy = self.config.update_proxy.clone();
        let (stage_tx, stage_rx) = async_channel::unbounded::<UpdateInstallStage>();
        cx.spawn(async move |this, cx| {
            while let Ok(stage) = stage_rx.recv().await {
                if this
                    .update(cx, |view, cx| {
                        view.update_status = UpdateStatus::DownloadingOnly(stage);
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let r = download_update_only(
                        &update,
                        token.as_deref(),
                        ignore_tls,
                        proxy.as_deref(),
                        |stage| {
                            let _ = stage_tx.try_send(stage);
                        },
                    );
                    drop(stage_tx);
                    match r {
                        Ok(saved_path) => {
                            let (auto_opened, open_error) = match open_downloaded_file(&saved_path)
                            {
                                Ok(()) => (true, None),
                                Err(open_err) => {
                                    let _ = reveal_in_file_manager(&saved_path);
                                    (false, Some(open_err.to_string()))
                                }
                            };
                            Ok(DownloadedUpdate {
                                update,
                                saved_path,
                                auto_opened,
                                open_error,
                            })
                        }
                        Err(err) => Err(err),
                    }
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                match res {
                    Ok(downloaded) => {
                        view.update_status = UpdateStatus::Downloaded(downloaded);
                    }
                    Err(err) => {
                        view.update_status = UpdateStatus::Error(err.to_string());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn open_downloaded_update_file(
        &mut self,
        path: std::path::PathBuf,
        cx: &mut Context<Self>,
    ) {
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { open_downloaded_file(&path) })
                .await;
            if let Err(err) = res {
                let _ = this.update(cx, |view, cx| {
                    if let UpdateStatus::Downloaded(ref mut dl) = view.update_status {
                        dl.auto_opened = false;
                        dl.open_error = Some(err.to_string());
                    } else {
                        view.update_status = UpdateStatus::Error(err.to_string());
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub(super) fn reveal_downloaded_update_file(
        &mut self,
        path: std::path::PathBuf,
        cx: &mut Context<Self>,
    ) {
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { reveal_in_file_manager(&path) })
                .await;
            if let Err(err) = res {
                let _ = this.update(cx, |view, cx| {
                    if let UpdateStatus::Downloaded(ref mut dl) = view.update_status {
                        dl.open_error = Some(err.to_string());
                    } else {
                        view.update_status = UpdateStatus::Error(err.to_string());
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub(super) fn open_settings(&mut self, tab: SettingsTab, window: &mut Window, cx: &mut Context<Self>) {
        self.hovered_pane_wt_menu = None;
        self.waiting_open = false;
        self.git_popover_open = false;
        self.action_menu_open = false;
        self.recording_shortcut = None;
        self.shortcut_conflict = None;
        self.settings_open = Some(tab);
        self.add_host_popup = None;
        self.editing_host_id = None;
        self.host_form = None;
        self.add_host_error = None;
        window.focus(&self.modal_focus, cx);
        cx.notify();
    }

    pub(super) fn make_host_form_input(
        &self,
        id: impl Into<SharedString>,
        initial: String,
        placeholder: impl Into<SharedString>,
        masked: bool,
        cx: &mut Context<Self>,
    ) -> Entity<TextInputView> {
        let theme = self.theme;
        let lang = self.lang();
        let ws_change = cx.entity().downgrade();
        let ws_submit = cx.entity().downgrade();
        let ws_cancel = cx.entity().downgrade();
        let ws_tab = cx.entity().downgrade();
        cx.new(|cx| {
            let mut inp = TextInputView::new_input(id, initial, placeholder, theme, false, cx);
            inp.masked = masked;
            inp.reveal_label = lang.pick("Show", "显示").into();
            inp.hide_label = lang.pick("Hide", "隐藏").into();
            inp.on_change = Some(Rc::new(move |_val, _w, cx| {
                if let Some(ws) = ws_change.upgrade() {
                    ws.update(cx, |this, cx| {
                        if this.add_host_error.is_some() {
                            this.add_host_error = None;
                            cx.notify();
                        }
                    });
                }
            }));
            inp.on_submit = Some(Rc::new(move |_val, _w, cx| {
                if let Some(ws) = ws_submit.upgrade() {
                    ws.update(cx, |this, cx| {
                        this.submit_add_host(cx);
                    });
                }
            }));
            inp.on_cancel = Some(Rc::new(move |_w, cx| {
                if let Some(ws) = ws_cancel.upgrade() {
                    ws.update(cx, |this, cx| {
                        this.cancel_host_form(cx);
                    });
                }
            }));
            inp.on_tab = Some(Rc::new(move |shift, window, cx| {
                if let Some(ws) = ws_tab.upgrade() {
                    ws.update(cx, |this, cx| {
                        this.cycle_host_form_focus(shift, window, cx);
                    });
                }
            }));
            inp
        })
    }

    pub(super) fn make_jump_hop_row(
        &self,
        id: u64,
        host: String,
        password: String,
        cx: &mut Context<Self>,
    ) -> JumpHopRowState {
        let lang = self.lang();
        let host_inp = self.make_host_form_input(
            format!("host-hop-addr-{id}"),
            host,
            lang.pick("user@bastion[:port] or alias", "user@跳板机[:端口] 或 SSH 别名"),
            false,
            cx,
        );
        let pw_inp = self.make_host_form_input(
            format!("host-hop-pw-{id}"),
            password,
            lang.pick("Password (opt.)", "密码（可选）"),
            true,
            cx,
        );
        JumpHopRowState {
            id,
            host: host_inp,
            password: pw_inp,
        }
    }

    pub(super) fn init_host_form(
        &mut self,
        label: String,
        address: String,
        backup_address: String,
        password: String,
        hops: Vec<JumpHopConfig>,
        backend: HostBackend,
        cx: &mut Context<Self>,
    ) {
        let lang = self.lang();
        let addr_ph = if backend == HostBackend::HerdrCore {
            lang.pick("ssh://user@host, alias, or local://", "ssh://user@host、SSH 别名或 local://")
        } else {
            lang.pick("ssh://user@host, Tailscale, HTTP, or local://", "ssh://user@host、Tailscale、HTTP 或 local://")
        };
        let backup_ph = if backend == HostBackend::HerdrCore {
            lang.pick(
                "Backup connection (optional, e.g. ssh://user@tailscale-host)",
                "备用连接（可选，如 ssh://user@tailscale-host）",
            )
        } else {
            lang.pick(
                "Backup connection (optional, e.g. Tailscale https:// or ssh://)",
                "备用连接（可选，如 Tailscale https:// 或 ssh://）",
            )
        };
        let label_inp = self.make_host_form_input(
            "host-form-label",
            label,
            lang.pick("Name (optional)", "名称（可选）"),
            false,
            cx,
        );
        let addr_inp = self.make_host_form_input("host-form-addr", address, addr_ph, false, cx);
        let backup_inp =
            self.make_host_form_input("host-form-backup", backup_address, backup_ph, false, cx);
        let pw_inp = self.make_host_form_input(
            "host-form-pw",
            password,
            lang.pick(
                "Target SSH Password (optional, blank = key / agent)",
                "目标主机 SSH 密码（可选，留空使用密钥 / agent）",
            ),
            true,
            cx,
        );
        let mut next_hop_id = 1u64;
        let hop_rows = hops
            .into_iter()
            .map(|h| {
                let rid = next_hop_id;
                next_hop_id += 1;
                self.make_jump_hop_row(rid, h.host, h.password.unwrap_or_default(), cx)
            })
            .collect();
        self.host_form = Some(HostFormState {
            label: label_inp,
            address: addr_inp,
            backup_address: backup_inp,
            password: pw_inp,
            hops: hop_rows,
            next_hop_id,
        });
    }

    pub(super) fn add_jump_hop_row(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(next_id) = self.host_form.as_ref().map(|f| f.next_hop_id) else {
            return;
        };
        let row = self.make_jump_hop_row(next_id, String::new(), String::new(), cx);
        let focus = row.host.read(cx).focus_handle.clone();
        if let Some(ref mut form) = self.host_form {
            form.next_hop_id += 1;
            form.hops.push(row);
        }
        window.focus(&focus, cx);
        cx.notify();
    }

    pub(super) fn remove_jump_hop_row(&mut self, row_id: u64, cx: &mut Context<Self>) {
        if let Some(ref mut form) = self.host_form {
            form.hops.retain(|r| r.id != row_id);
        }
        self.add_host_error = None;
        cx.notify();
    }

    pub(super) fn cancel_host_form(&mut self, cx: &mut Context<Self>) {
        if self.editing_host_id.is_some() {
            self.editing_host_id = None;
        } else {
            self.add_host_popup = None;
        }
        self.host_form = None;
        self.add_host_error = None;
        cx.notify();
    }

    pub(super) fn cycle_host_form_focus(&self, shift: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ref form) = self.host_form else {
            return;
        };
        let mut handles: Vec<FocusHandle> = Vec::with_capacity(4 + form.hops.len() * 2);
        handles.push(form.label.read(cx).focus_handle.clone());
        handles.push(form.address.read(cx).focus_handle.clone());
        handles.push(form.backup_address.read(cx).focus_handle.clone());
        handles.push(form.password.read(cx).focus_handle.clone());
        for hop in &form.hops {
            handles.push(hop.host.read(cx).focus_handle.clone());
            handles.push(hop.password.read(cx).focus_handle.clone());
        }
        if handles.is_empty() {
            return;
        }
        let cur = handles.iter().position(|h| h.is_focused(window)).unwrap_or(0);
        let next = if shift {
            (cur + handles.len() - 1) % handles.len()
        } else {
            (cur + 1) % handles.len()
        };
        window.focus(&handles[next], cx);
    }

    pub(super) fn focused_host_form_input(&self, window: &Window, cx: &gpui::App) -> Option<Entity<TextInputView>> {
        let form = self.host_form.as_ref()?;
        for inp in [&form.label, &form.address, &form.backup_address, &form.password] {
            if inp.read(cx).focus_handle.is_focused(window) {
                return Some(inp.clone());
            }
        }
        for hop in &form.hops {
            if hop.host.read(cx).focus_handle.is_focused(window) {
                return Some(hop.host.clone());
            }
            if hop.password.read(cx).focus_handle.is_focused(window) {
                return Some(hop.password.clone());
            }
        }
        None
    }

    pub(super) fn open_add_host_popup(
        &mut self,
        tab: AddHostPopupTab,
        from_host_id: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.settings_open = Some(SettingsTab::Hosts);
        self.editing_host_id = None;
        self.add_host_error = None;
        if tab == AddHostPopupTab::Manual {
            self.init_host_form(
                String::new(),
                String::new(),
                String::new(),
                String::new(),
                Vec::new(),
                self.add_host_backend,
                cx,
            );
            if let Some(ref form) = self.host_form {
                let focus = form.address.read(cx).focus_handle.clone();
                window.focus(&focus, cx);
            }
        } else {
            self.host_form = None;
            self.backend.send(HostCommand::DiscoverRemotes { from_host_id });
        }
        self.add_host_popup = Some(tab);
        cx.notify();
    }

    pub(super) fn start_edit_host(&mut self, cfg: &HostConfig, window: &mut Window, cx: &mut Context<Self>) {
        self.add_host_popup = None;
        self.editing_host_id = Some(cfg.id.clone());
        self.add_host_backend = cfg.backend;
        self.add_host_error = None;
        self.init_host_form(
            cfg.label.clone(),
            cfg.url.clone(),
            cfg.backup_url.clone().unwrap_or_default(),
            cfg.ssh_password.clone().unwrap_or_default(),
            cfg.effective_jump_hops(),
            cfg.backend,
            cx,
        );
        if let Some(ref form) = self.host_form {
            let focus = form.label.read(cx).focus_handle.clone();
            window.focus(&focus, cx);
        }
        cx.notify();
    }

    pub(super) fn toggle_waiting_popover(&mut self, cx: &mut Context<Self>) {
        self.hovered_pane_wt_menu = None;
        if self.pinned_sidebar_panel == Some(PinnedSidebarPanel::Waiting) {
            self.unpin_sidebar_panel(cx);
            return;
        }
        self.waiting_open = !self.waiting_open;
        if self.waiting_open {
            self.waiting_query.clear();
            self.git_popover_open = false;
            self.session_switcher_open = false;
            self.action_menu_open = false;
            self.recording_shortcut = None;
            self.shortcut_conflict = None;
            self.settings_open = None;
        }
        cx.notify();
    }

    pub(super) fn toggle_session_switcher(&mut self, cx: &mut Context<Self>) {
        self.hovered_pane_wt_menu = None;
        self.session_switcher_open = !self.session_switcher_open;
        if self.session_switcher_open {
            self.session_switcher_query.clear();
            self.waiting_open = false;
            self.git_popover_open = false;
            self.shell_picker_open = false;
            self.action_menu_open = false;
            self.context_menu = None;
            self.recording_shortcut = None;
            self.shortcut_conflict = None;
            self.settings_open = None;
        }
        cx.notify();
    }

    pub(super) fn toggle_git_popover(&mut self, cx: &mut Context<Self>) {
        self.hovered_pane_wt_menu = None;
        if self.pinned_sidebar_panel == Some(PinnedSidebarPanel::Git) {
            self.unpin_sidebar_panel(cx);
            return;
        }
        self.git_popover_open = !self.git_popover_open;
        if self.git_popover_open {
            self.git_popover_query.clear();
            self.waiting_open = false;
            self.session_switcher_open = false;
            self.action_menu_open = false;
            self.recording_shortcut = None;
            self.shortcut_conflict = None;
            self.settings_open = None;
            // Gently refresh active focused pane's git worktrees when opening the popover
            self.refresh_active_pane_worktrees();
        }
        cx.notify();
    }

    pub(super) fn open_action_menu(&mut self, cx: &mut Context<Self>) {
        self.hovered_pane_wt_menu = None;
        self.action_menu_open = !self.action_menu_open;
        if self.action_menu_open {
            self.waiting_open = false;
            self.git_popover_open = false;
            self.session_switcher_open = false;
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

    pub(super) fn filtered_actions(&self) -> Vec<AppAction> {
        let lang = self.lang();
        AppAction::ALL
            .iter()
            .copied()
            .filter(|&a| action_matches_query(a, &self.config, lang, &self.action_query))
            .collect()
    }

    pub(super) fn run_action(&mut self, action: AppAction, window: &mut Window, cx: &mut Context<Self>) {
        match action {
            AppAction::ActionMenu => self.open_action_menu(cx),
            AppAction::ShowWaiting => self.toggle_waiting_popover(cx),
            AppAction::ToggleSidebar => self.toggle_sidebar(cx),
            AppAction::NewTab => {
                if let (Some(hid), Some(sid)) = (self.selected_host_id.clone(), self.selected_session_id.clone()) {
                    let shell = self.default_shell_for_host(&hid);
                    self.pending_focus_new_window = Some((hid.clone(), sid.clone()));
                    self.backend.send(HostCommand::NewWindow {
                        host_id: hid,
                        session_id: sid,
                        anchor_block_id: self.focused_block_id.clone(),
                        shell,
                    });
                }
            }
            AppAction::NewFloatingPane => {
                if let (Some(hid), Some(sid)) = (self.selected_host_id.clone(), self.selected_session_id.clone()) {
                    let shell = self.default_shell_for_host(&hid);
                    self.pending_focus_new_block = Some((hid.clone(), sid.clone()));
                    self.backend.send(HostCommand::NewFloatingPane {
                        host_id: hid,
                        session_id: sid,
                        window_id: self.selected_window_id.clone(),
                        anchor_block_id: self.focused_block_id.clone(),
                        shell,
                    });
                }
            }
            AppAction::ToggleFloatPane => {
                if let (Some(hid), Some(sid), Some(bid)) = (
                    self.selected_host_id.clone(),
                    self.selected_session_id.clone(),
                    self.focused_block_id.clone(),
                ) {
                    let active_win = self
                        .snapshots
                        .iter()
                        .find(|h| h.config.id == hid)
                        .and_then(|h| h.views.get(&sid))
                        .and_then(|v| {
                            self.selected_window_id
                                .as_deref()
                                .and_then(|wid| v.windows.iter().find(|w| w.window_id == wid))
                                .or_else(|| v.windows.first())
                        });
                    if let Some(win) = active_win {
                        if win.is_block_floating(&bid) {
                            self.backend.send(HostCommand::UnfloatBlock {
                                host_id: hid,
                                session_id: sid,
                                block_id: bid,
                                anchor_tiled_block_id: win.first_tiled_block_id().map(String::from),
                            });
                        } else if win.terminal_blocks().len() > 1 {
                            self.backend.send(HostCommand::FloatBlock {
                                host_id: hid,
                                session_id: sid,
                                window_id: Some(win.window_id.clone()),
                                block_id: bid,
                            });
                        }
                    }
                }
            }
            AppAction::SplitRight | AppAction::SplitDown => {
                if let (Some(hid), Some(sid), Some(bid)) = (
                    self.selected_host_id.clone(),
                    self.selected_session_id.clone(),
                    self.focused_block_id.clone(),
                ) {
                    let dir = if action == AppAction::SplitDown { "vertical" } else { "horizontal" };
                    let shell = self.default_shell_for_host(&hid);
                    self.pending_focus_new_block = Some((hid.clone(), sid.clone()));
                    self.backend.send(HostCommand::SplitBlock {
                        host_id: hid,
                        session_id: sid,
                        anchor_block_id: bid,
                        direction: dir.into(),
                        shell,
                    });
                }
            }
            AppAction::ZoomPane => {
                if let (Some(hid), Some(sid), Some(bid)) = (
                    self.selected_host_id.clone(),
                    self.selected_session_id.clone(),
                    self.focused_block_id.clone(),
                ) {
                    self.trigger_zoom_anim();
                    self.backend.send(HostCommand::ZoomBlock {
                        host_id: hid,
                        session_id: sid,
                        block_id: bid,
                    });
                    cx.notify();
                }
            }
            AppAction::FindInTerminal => {
                self.open_terminal_search(window, cx);
            }
            AppAction::CopyCurrentPath => {
                self.copy_focused_pane_path(cx);
            }
            AppAction::ClearTerminal => {
                if let (Some(hid), Some(sid), Some(bid)) = (
                    self.selected_host_id.clone(),
                    self.selected_session_id.clone(),
                    self.focused_block_id.clone(),
                ) {
                    self.backend.send(HostCommand::ClearBlock {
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
            AppAction::NextPane | AppAction::PrevPane => {
                self.navigate_pane_cycle(action == AppAction::NextPane, cx);
                self.focus_active_terminal_after_switch(window, cx);
            }
            AppAction::FocusPaneUp => {
                self.navigate_pane_direction(PaneFocusDirection::Up, cx);
                self.focus_active_terminal_after_switch(window, cx);
            }
            AppAction::FocusPaneDown => {
                self.navigate_pane_direction(PaneFocusDirection::Down, cx);
                self.focus_active_terminal_after_switch(window, cx);
            }
            AppAction::FocusPaneLeft => {
                self.navigate_pane_direction(PaneFocusDirection::Left, cx);
                self.focus_active_terminal_after_switch(window, cx);
            }
            AppAction::FocusPaneRight => {
                self.navigate_pane_direction(PaneFocusDirection::Right, cx);
                self.focus_active_terminal_after_switch(window, cx);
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
                                self.focus_active_terminal_after_switch(window, cx);
                            }
                        }
                    }
                }
            }
            AppAction::SelectTab1
            | AppAction::SelectTab2
            | AppAction::SelectTab3
            | AppAction::SelectTab4
            | AppAction::SelectTab5
            | AppAction::SelectTab6
            | AppAction::SelectTab7
            | AppAction::SelectTab8
            | AppAction::SelectTab9 => {
                if let Some(target_slot) = action.select_tab_index() {
                    if let (Some(hid), Some(sid)) = (self.selected_host_id.as_deref(), self.selected_session_id.as_deref()) {
                        if let Some(h) = self.snapshots.iter().find(|h| h.config.id == hid) {
                            if let Some(v) = h.views.get(sid) {
                                if !v.windows.is_empty() {
                                    let idx = if target_slot == 8 {
                                        // Cmd+9 / Ctrl+9 / Alt+9 jumps to the last tab
                                        v.windows.len() - 1
                                    } else {
                                        target_slot
                                    };
                                    if let Some(win) = v.windows.get(idx) {
                                        let wid = win.window_id.clone();
                                        self.select_window(wid, cx);
                                        self.focus_active_terminal_after_switch(window, cx);
                                    }
                                }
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
                    let shell = self.default_shell_for_host(&hid);
                    self.pending_focus_new_session = Some(hid.clone());
                    self.backend.send(HostCommand::NewSession {
                        host_id: hid,
                        label: None,
                        shell,
                    });
                }
            }
            AppAction::RenameSession => {
                if let (Some(hid), Some(sid)) = (self.selected_host_id.clone(), self.selected_session_id.clone()) {
                    let current = self
                        .snapshots
                        .iter()
                        .find(|h| h.config.id == hid)
                        .and_then(|h| h.sessions.iter().find(|s| s.session_id == sid))
                        .map(|s| s.label.clone())
                        .unwrap_or_default();
                    self.open_rename_dialog(
                        RenameTarget::Session { host_id: hid, session_id: sid },
                        current,
                        window,
                        cx,
                    );
                }
            }
            AppAction::RenameTab => {
                if let (Some(hid), Some(sid), Some(wid)) = (
                    self.selected_host_id.clone(),
                    self.selected_session_id.clone(),
                    self.selected_window_id.clone(),
                ) {
                    let current = self
                        .snapshots
                        .iter()
                        .find(|h| h.config.id == hid)
                        .and_then(|h| h.views.get(&sid))
                        .and_then(|v| v.windows.iter().find(|w| w.window_id == wid))
                        .and_then(|w| custom_window_label(w).map(String::from))
                        .unwrap_or_default();
                    self.open_rename_dialog(
                        RenameTarget::Window {
                            host_id: hid,
                            session_id: sid,
                            window_id: wid,
                        },
                        current,
                        window,
                        cx,
                    );
                }
            }
            AppAction::RenamePane => {
                if let (Some(hid), Some(sid), Some(bid)) = (
                    self.selected_host_id.clone(),
                    self.selected_session_id.clone(),
                    self.focused_block_id.clone(),
                ) {
                    let current = self
                        .snapshots
                        .iter()
                        .find(|h| h.config.id == hid)
                        .and_then(|h| h.views.get(&sid))
                        .and_then(|v| {
                            v.windows
                                .iter()
                                .flat_map(|w| w.blocks())
                                .find(|b| b.block_id == bid)
                                .and_then(|b| custom_block_label(b.label.as_deref()).map(String::from))
                        })
                        .unwrap_or_default();
                    self.open_rename_dialog(
                        RenameTarget::Block {
                            host_id: hid,
                            session_id: sid,
                            block_id: bid,
                        },
                        current,
                        window,
                        cx,
                    );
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
            AppAction::CheckForUpdates => {
                self.open_settings(SettingsTab::General, window, cx);
                self.check_for_updates(false, cx);
            }
            AppAction::OpenSettings => self.open_settings(SettingsTab::General, window, cx),
        }
    }

    pub(super) fn get_or_create_terminal(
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
        let lang = self.lang();
        let copy_on_select = self.config.copy_on_select;
        let win_preset = self.config.windows_shortcut_preset;
        let focused = self.focused_block_id.as_deref() == Some(block_id);
        let hid = host_id.to_string();
        let sid = session_id.to_string();
        let bid = block_id.to_string();
        let entity = cx.new(|cx| {
            TerminalView::new(
                hid,
                sid,
                bid,
                backend,
                font_size,
                font_family,
                theme,
                lang,
                copy_on_select,
                win_preset,
                focused,
                cx,
            )
        });
        cx.subscribe(&entity, |this, _tv, ev: &crate::ui::terminal_view::TerminalViewEvent, cx| {
            match ev {
                crate::ui::terminal_view::TerminalViewEvent::OpenImagePreview {
                    host_id,
                    block_id,
                    source,
                } => {
                    this.open_image_preview(host_id.clone(), block_id.clone(), source.clone(), cx);
                }
            }
        })
        .detach();
        self.terminals.insert(key, entity.clone());
        entity
    }

    pub(super) fn is_agent_chat_active(&self, host_id: &str, block_id: &str) -> bool {
        self.agent_chat_panes
            .contains(&(host_id.to_string(), block_id.to_string()))
    }

    pub(super) fn persist_agent_chat_panes(&mut self) {
        let mut keys: Vec<String> = self
            .agent_chat_panes
            .iter()
            .map(|(h, b)| format!("{h}::{b}"))
            .collect();
        keys.sort();
        if keys.len() > 200 {
            keys.truncate(200);
        }
        self.config.agent_chat_panes = keys;
        let _ = self.config.save();
    }

    pub(super) fn set_agent_chat_active(
        &mut self,
        active: bool,
        host_id: &str,
        block_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = (host_id.to_string(), block_id.to_string());
        let changed = if active {
            self.agent_chat_panes.insert(key)
        } else {
            self.agent_chat_panes.remove(&key)
        };
        if changed {
            self.persist_agent_chat_panes();
        }
        self.pending_terminal_focus = true;
        self.focus_active_terminal_after_switch(window, cx);
        cx.notify();
    }

    pub(super) fn toggle_agent_chat(
        &mut self,
        host_id: &str,
        block_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let next = !self.is_agent_chat_active(host_id, block_id);
        self.set_agent_chat_active(next, host_id, block_id, window, cx);
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn get_or_create_agent_chat(
        &mut self,
        host_id: &str,
        session_id: &str,
        block_id: &str,
        status_state: Option<String>,
        agent_kind_hint: retty_core::agent_chat::AgentKind,
        cwd: Option<String>,
        pane_title: String,
        cx: &mut Context<Self>,
    ) -> Entity<AgentChatPaneView> {
        let key = (host_id.to_string(), block_id.to_string());
        self.rendered_chat_keys.insert(key.clone());
        if let Some(existing) = self.agent_chats.get(&key) {
            let entity = existing.clone();
            let copy_on_select = self.config.copy_on_select;
            let chat_follow_latest = self.config.chat_follow_latest;
            let lang = self.lang();
            let needs_update = {
                let v = entity.read(cx);
                !v.is_visible
                    || v.copy_on_select != copy_on_select
                    || v.config_follow_latest != chat_follow_latest
                    || v.font_family.as_ref() != self.config.font_family.as_str()
                    || v.session_id != session_id
                    || v.theme.name != self.theme.name
                    || v.theme.dark != self.theme.dark
                    || v.lang != lang
                    || v.status_state != status_state
                    || v.agent_kind_hint != agent_kind_hint
                    || v.cwd != cwd
                    || v.pane_title != pane_title
            };
            if needs_update {
                let font_family: SharedString = self.config.font_family.clone().into();
                let image_proxy = self
                    .config
                    .update_proxy
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(String::from);
                let image_ignore_tls = self.config.update_ignore_tls_errors;
                entity.update(cx, |view, cx| {
                    view.copy_on_select = copy_on_select;
                    view.image_proxy = image_proxy;
                    view.image_ignore_tls = image_ignore_tls;
                    if view.config_follow_latest != chat_follow_latest {
                        view.config_follow_latest = chat_follow_latest;
                        view.follow_latest = chat_follow_latest;
                        view.user_disabled_follow = !chat_follow_latest;
                        if chat_follow_latest {
                            view.needs_scroll_bottom = true;
                        }
                    }
                    view.font_family = font_family;
                    view.sync_context(
                        session_id,
                        self.theme,
                        lang,
                        status_state,
                        agent_kind_hint,
                        cwd,
                        pane_title,
                        true,
                        cx,
                    );
                });
            }
            return entity;
        }

        let backend = self.backend.clone();
        let cache = self.agent_chat_cache.clone();
        let theme = self.theme;
        let lang = self.lang();
        let copy_on_select = self.config.copy_on_select;
        let chat_follow_latest = self.config.chat_follow_latest;
        let font_family: SharedString = self.config.font_family.clone().into();
        let image_proxy = self
            .config
            .update_proxy
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from);
        let image_ignore_tls = self.config.update_ignore_tls_errors;
        let hid = host_id.to_string();
        let sid = session_id.to_string();
        let bid = block_id.to_string();
        let entity = cx.new(|ecx| {
            let mut v = AgentChatPaneView::new(
                hid,
                sid,
                bid,
                backend,
                cache,
                theme,
                lang,
                status_state,
                agent_kind_hint,
                cwd,
                pane_title,
                ecx,
            );
            v.copy_on_select = copy_on_select;
            v.image_proxy = image_proxy;
            v.image_ignore_tls = image_ignore_tls;
            v.follow_latest = chat_follow_latest;
            v.config_follow_latest = chat_follow_latest;
            v.font_family = font_family;
            v
        });
        cx.subscribe(&entity, |this, _chat, ev: &AgentChatPaneEvent, cx| {
            match ev {
                AgentChatPaneEvent::SwitchToTerminal { host_id, block_id } => {
                    let key = (host_id.clone(), block_id.clone());
                    if this.agent_chat_panes.remove(&key) {
                        this.persist_agent_chat_panes();
                    }
                    this.pending_terminal_focus = true;
                    cx.notify();
                }
                AgentChatPaneEvent::OpenImagePreview {
                    host_id,
                    block_id,
                    path,
                    cwd,
                } => {
                    this.open_image_preview(
                        host_id.clone(),
                        block_id.clone(),
                        crate::image_preview::ImagePreviewSource::from_raw(
                            path.clone(),
                            cwd.clone(),
                        ),
                        cx,
                    );
                }
                AgentChatPaneEvent::AttachFiles { host_id, block_id } => {
                    this.prompt_attach_files_for_pane(host_id.clone(), block_id.clone(), cx);
                }
                AgentChatPaneEvent::FocusPane { host_id, block_id } => {
                    let changed = this.selected_host_id.as_deref() != Some(host_id.as_str())
                        || this.focused_block_id.as_deref() != Some(block_id.as_str());
                    if changed {
                        this.selected_host_id = Some(host_id.clone());
                        this.focused_block_id = Some(block_id.clone());
                        if let (Some(sid), Some(wid)) = (
                            this.selected_session_id.clone(),
                            this.selected_window_id.clone(),
                        ) {
                            this.window_focused_block
                                .insert((host_id.clone(), sid, wid), block_id.clone());
                        }
                        this.record_selection_memory();
                        cx.notify();
                    }
                }
            }
        })
        .detach();
        self.agent_chats.insert(key, entity.clone());
        entity
    }

    pub(super) fn clear_terminal_agent_usage(&mut self, host_id: &str, block_id: &str) {
        let key = (host_id.to_string(), block_id.to_string());
        self.terminal_agent_usage.remove(&key);
        self.terminal_usage_last_poll.remove(&key);
        self.terminal_usage_was_working.remove(&key);
        self.terminal_usage_probing.remove(&key);
        self.terminal_usage_session.remove(&key);
    }

    pub(super) fn poll_terminal_agent_usage(
        &mut self,
        host_id: &str,
        block_id: &str,
        agent_kind: retty_core::agent_chat::AgentKind,
        is_working: bool,
        cx: &mut Context<Self>,
    ) -> Option<retty_core::agent_chat::AgentUsageSummary> {
        let key = (host_id.to_string(), block_id.to_string());

        // Seed immediately from an existing AgentChatPaneView snapshot if we haven't polled yet.
        if !self.terminal_agent_usage.contains_key(&key) {
            if let Some(chat_entity) = self.agent_chats.get(&key) {
                if let Some(u) = chat_entity.read(cx).latest_usage() {
                    self.terminal_agent_usage.insert(key.clone(), u);
                }
            }
        }

        let prev_working = self
            .terminal_usage_was_working
            .insert(key.clone(), is_working)
            .unwrap_or(false);
        let just_finished_turn = prev_working && !is_working;

        let now = std::time::Instant::now();
        let interval = if is_working {
            Duration::from_millis(4000)
        } else {
            Duration::from_millis(15000)
        };
        let due = just_finished_turn
            || self
                .terminal_usage_last_poll
                .get(&key)
                .is_none_or(|t| now.duration_since(*t) >= interval);

        if due && !self.terminal_usage_in_flight.contains(&key) {
            self.terminal_usage_in_flight.insert(key.clone());
            self.terminal_usage_last_poll.insert(key.clone(), now);
            let cached_session = if just_finished_turn {
                None
            } else {
                self.terminal_usage_session
                    .get(&key)
                    .filter(|(_, _, cached_kind, ts)| {
                        *cached_kind == agent_kind
                            && now.duration_since(*ts) < Duration::from_secs(30)
                    })
                    .map(|(sid, spath, _, _)| (sid.clone(), spath.clone()))
            };
            let (cached_sid, cached_path) = match cached_session {
                Some((sid, spath)) => (Some(sid), Some(spath)),
                None => (None, None),
            };
            let rx = self.backend.agent_chat_fetch_snapshot(
                self.agent_chat_cache.clone(),
                host_id.to_string(),
                block_id.to_string(),
                cached_sid,
                cached_path,
                Some(agent_kind),
                false,
            );
            let key_done = key.clone();
            cx.spawn(async move |this, cx| {
                let res = rx.recv().await.ok().and_then(|r| r.ok());
                let _ = this.update(cx, |view, cx| {
                    view.terminal_usage_in_flight.remove(&key_done);
                    if let Some(snap) = res {
                        if !snap.session_path.is_empty() {
                            view.terminal_usage_session.insert(
                                key_done.clone(),
                                (
                                    snap.session_id.clone(),
                                    snap.session_path.clone(),
                                    snap.agent,
                                    std::time::Instant::now(),
                                ),
                            );
                        }
                        if let Some(u) = snap.usage.filter(|u| !u.is_empty()) {
                            let changed =
                                view.terminal_agent_usage.get(&key_done) != Some(&u);
                            if changed {
                                view.terminal_agent_usage.insert(key_done.clone(), u);
                                cx.notify();
                            }
                        }
                    } else {
                        view.terminal_usage_session.remove(&key_done);
                    }
                });
            })
            .detach();
        } else if just_finished_turn {
            // A poll was already in flight as the turn finished; trigger one clean follow-up once
            // the transcript settles.
            let key_fu = key.clone();
            cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(1200))
                    .await;
                let _ = this.update(cx, |view, cx| {
                    view.terminal_usage_last_poll.remove(&key_fu);
                    cx.notify();
                });
            })
            .detach();
        }

        self.terminal_agent_usage.get(&key).cloned()
    }

    /// Manually trigger the agent's inner `/usage` (or `/status` for Codex) inside the pane PTY,
    /// scrape updated quota windows, and cleanly dismiss the modal with `Esc`.
    pub(super) fn refresh_terminal_usage(
        &mut self,
        host_id: String,
        session_id: String,
        window_id: String,
        block_id: String,
        agent_kind: retty_core::agent_chat::AgentKind,
        cx: &mut Context<Self>,
    ) {
        self.focus_pane(
            host_id.clone(),
            session_id.clone(),
            window_id,
            block_id.clone(),
            cx,
        );
        let key = (host_id.clone(), block_id.clone());
        if !self.terminal_usage_probing.insert(key.clone()) {
            return;
        }
        let active_model = self
            .terminal_agent_usage
            .get(&key)
            .and_then(|u| u.model.clone());
        let rx = self.backend.agent_chat_probe_usage_via_slash(
            self.agent_chat_cache.clone(),
            host_id,
            session_id,
            block_id,
            agent_kind,
            active_model,
            true,
        );
        cx.notify();
        cx.spawn(async move |this, cx| {
            let fresh = rx.recv().await.ok().and_then(|r| r.ok()).flatten();
            let _ = this.update(cx, |view, cx| {
                view.terminal_usage_probing.remove(&key);
                if let Some(u) = fresh {
                    let entry = view.terminal_agent_usage.entry(key.clone()).or_default();
                    if let Some(plan) = u.plan_label {
                        if entry.plan_label.is_none() || plan != "Sub" {
                            entry.plan_label = Some(plan);
                        }
                    }
                    if !u.quota_windows.is_empty() {
                        entry.quota_windows = u.quota_windows;
                    }
                    if u.cost_label.is_some() {
                        entry.cost_label = u.cost_label;
                    }
                    if entry.model.is_none() && u.model.is_some() {
                        entry.model = u.model;
                    }
                }
                view.terminal_usage_last_poll.remove(&key);
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn prompt_attach_files_for_pane(
        &mut self,
        host_id: String,
        block_id: String,
        cx: &mut Context<Self>,
    ) {
        let rx = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: None,
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await {
                if !paths.is_empty() {
                    let _ = this.update(cx, |view, cx| {
                        if view.is_agent_chat_active(&host_id, &block_id) {
                            if let Some(chat) = view.agent_chats.get(&(host_id, block_id)).cloned() {
                                chat.update(cx, |cv, cx| {
                                    cv.stage_local_paths(paths, cx);
                                });
                            }
                        } else if let Some(term) = view.terminals.get(&(host_id, block_id)).cloned() {
                            term.update(cx, |tv, cx| {
                                tv.attach_external_paths(paths, cx);
                            });
                        }
                    });
                }
            }
        })
        .detach();
    }

    pub(super) fn open_image_preview(
        &mut self,
        host_id: String,
        block_id: String,
        mut source: crate::image_preview::ImagePreviewSource,
        cx: &mut Context<Self>,
    ) {
        if let crate::image_preview::ImagePreviewSource::FilePath { ref raw_path, .. } = source {
            if let Some(url) = crate::image_preview::extract_http_url(raw_path) {
                source = crate::image_preview::ImagePreviewSource::Url(url);
            }
        }
        let host_snap = self.snapshots.iter().find(|h| h.config.id == host_id);
        let host_label = host_snap
            .map(|h| h.config.label.clone())
            .unwrap_or_else(|| host_id.clone());

        // Fill in pane cwd from BlockMeta when OSC 7 pwd wasn't set on the VT terminal
        if let crate::image_preview::ImagePreviewSource::FilePath { ref mut cwd, .. } = source {
            if cwd.as_deref().is_none_or(|s| s.trim().is_empty()) {
                *cwd = host_snap
                    .and_then(|h| h.blocks.get(&block_id))
                    .and_then(|m| m.pwd.clone());
            }
        }

        let (title, source_label, open_url) = match &source {
            crate::image_preview::ImagePreviewSource::Url(u) => (
                crate::image_preview::display_filename(u),
                u.clone(),
                Some(u.clone()),
            ),
            crate::image_preview::ImagePreviewSource::FilePath { raw_path, cwd } => {
                let resolved =
                    crate::image_preview::resolve_path_against_cwd(raw_path, cwd.as_deref());
                (
                    crate::image_preview::display_filename(&resolved),
                    resolved,
                    None,
                )
            }
        };

        static NEXT_IMG_REQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let req_id = NEXT_IMG_REQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.image_preview = Some(ImagePreviewState {
            request_id: req_id,
            host_label,
            title,
            source_label,
            open_url,
            zoom: None,
            status: ImagePreviewStatus::Loading,
        });
        cx.notify();

        let proxy = self
            .config
            .update_proxy
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from);
        let ignore_tls = self.config.update_ignore_tls_errors;
        let rx = self
            .backend
            .fetch_image_preview(host_id, source, proxy, ignore_tls);

        cx.spawn(async move |this, cx| {
            let fetched = match rx.recv().await {
                Ok(res) => res,
                Err(_) => Err(anyhow::anyhow!("Image fetch cancelled")),
            };
            let decoded = match fetched {
                Ok((bytes, resolved_path)) => {
                    let dec = cx
                        .background_executor()
                        .spawn(async move { crate::image_preview::decode_image_bytes(&bytes) })
                        .await;
                    dec.map(|img| (img, resolved_path))
                }
                Err(e) => Err(e),
            };
            let _ = this.update(cx, |view, cx| {
                if let Some(ref mut st) = view.image_preview {
                    if st.request_id == req_id {
                        match decoded {
                            Ok((img, resolved_path)) => {
                                st.source_label = resolved_path;
                                st.status = ImagePreviewStatus::Ready(img);
                            }
                            Err(e) => {
                                st.status = ImagePreviewStatus::Error(e.to_string());
                            }
                        }
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    pub(super) fn handle_global_key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let ks = &ev.keystroke;
        if (self.floating_drag.is_some() || self.split_drag.is_some())
            && ks.key.eq_ignore_ascii_case("escape")
        {
            self.floating_drag = None;
            self.split_drag = None;
            cx.notify();
            cx.stop_propagation();
            return;
        }
        if self.rename_dialog.is_some() {
            if ks.key.eq_ignore_ascii_case("escape") {
                self.rename_dialog = None;
                cx.notify();
                cx.stop_propagation();
            }
            return;
        }
        if self.worktree_modal.is_some() {
            if ks.key.eq_ignore_ascii_case("escape") {
                self.worktree_modal = None;
                cx.notify();
                cx.stop_propagation();
            } else if matches!(self.worktree_modal, Some(WorktreeModalState::Delete { .. }))
                && (ks.key.eq_ignore_ascii_case("enter") || ks.key.eq_ignore_ascii_case("return"))
            {
                self.submit_worktree_modal(cx);
                cx.stop_propagation();
            }
            return;
        }
        if self.image_preview.is_some() {
            if ks.key.eq_ignore_ascii_case("escape") {
                self.image_preview = None;
                cx.notify();
                cx.stop_propagation();
            } else if ks.key == "+" || ks.key == "=" {
                if let Some(ref mut st) = self.image_preview {
                    let next = (st.zoom.unwrap_or(1.0) * 1.25).clamp(0.2, 6.0);
                    st.zoom = Some(next);
                }
                cx.notify();
                cx.stop_propagation();
            } else if ks.key == "-" {
                if let Some(ref mut st) = self.image_preview {
                    let next = (st.zoom.unwrap_or(1.0) / 1.25).clamp(0.2, 6.0);
                    st.zoom = Some(next);
                }
                cx.notify();
                cx.stop_propagation();
            } else if ks.key == "0" {
                if let Some(ref mut st) = self.image_preview {
                    st.zoom = None;
                }
                cx.notify();
                cx.stop_propagation();
            }
            return;
        }
        if self.recent_updates_open {
            if ks.key.eq_ignore_ascii_case("escape") {
                self.recent_updates_open = false;
                cx.notify();
                cx.stop_propagation();
            }
            return;
        }
        if let Some(ref guide) = self.server_install_guide {
            if ks.key.eq_ignore_ascii_case("escape") {
                let is_running = guide
                    .install_task_id
                    .and_then(|id| self.backend.server_install_task(id))
                    .is_some_and(|s| s.running);
                if !is_running {
                    self.server_install_guide = None;
                    cx.notify();
                }
                cx.stop_propagation();
            }
            return;
        }
        if self.about_open {
            if ks.key.eq_ignore_ascii_case("escape") {
                self.about_open = false;
                cx.notify();
                cx.stop_propagation();
            }
            return;
        }
        if self.context_menu.is_some() {
            if ks.key.eq_ignore_ascii_case("escape") {
                self.context_menu = None;
                cx.notify();
                cx.stop_propagation();
            }
            return;
        }
        if self.hovered_pane_wt_menu.is_some() && ks.key.eq_ignore_ascii_case("escape") {
            self.hovered_pane_wt_menu = None;
            cx.notify();
            cx.stop_propagation();
            return;
        }
        if self.shell_picker_open && ks.key.eq_ignore_ascii_case("escape") {
            self.shell_picker_open = false;
            cx.notify();
            cx.stop_propagation();
            return;
        }
        if self.action_menu_open {
            self.handle_action_menu_key(ev, window, cx);
            return;
        }
        if self.waiting_open {
            self.handle_waiting_key(ev, cx);
            return;
        }
        if self.git_popover_open {
            self.handle_git_popover_key(ev, cx);
            return;
        }
        if self.session_switcher_open {
            self.handle_session_switcher_key(ev, cx);
            return;
        }
        if self.settings_open.is_some() {
            self.handle_settings_key(ev, cx);
            return;
        }
        if self.is_sidebar_filter_focused(window, cx) {
            return;
        }
        if let Some(ref search) = self.terminal_search {
            let search_focused = search.input.read(cx).focus_handle.is_focused(window);
            if self.config.match_action(ks) == Some(AppAction::FindInTerminal) {
                self.open_terminal_search(window, cx);
                cx.stop_propagation();
                return;
            }
            if ks.key.eq_ignore_ascii_case("escape") {
                self.close_terminal_search(cx);
                cx.stop_propagation();
                return;
            }
            let next_prev_mod = if cfg!(target_os = "macos") {
                ks.modifiers.platform && !ks.modifiers.control && !ks.modifiers.alt
            } else {
                ks.modifiers.control && !ks.modifiers.alt
            };
            if ks.key.eq_ignore_ascii_case("f3")
                || (next_prev_mod && ks.key.eq_ignore_ascii_case("g"))
            {
                self.step_terminal_search(!ks.modifiers.shift, cx);
                cx.stop_propagation();
                return;
            }
            if search_focused {
                return;
            }
        }
        if let Some(action) = self.config.match_action(ks) {
            self.run_action(action, window, cx);
            cx.stop_propagation();
        }
    }

    pub(super) fn handle_waiting_key(&mut self, ev: &KeyDownEvent, cx: &mut Context<Self>) {
        let ks = &ev.keystroke;
        cx.stop_propagation();
        if self.config.match_action(ks) == Some(AppAction::ShowWaiting) {
            self.waiting_open = false;
            cx.notify();
            return;
        }
        let is_paste = (ks.modifiers.platform || (ks.modifiers.control && !cfg!(target_os = "macos")))
            && ks.key.eq_ignore_ascii_case("v");
        if is_paste {
            if let Some(item) = cx.read_from_clipboard() {
                if let Some(text) = item.text() {
                    let clean: String = text.chars().filter(|c| !c.is_control()).collect();
                    if !clean.is_empty() {
                        self.waiting_query.push_str(&clean);
                        cx.notify();
                    }
                }
            }
            return;
        }
        match ks.key.to_ascii_lowercase().as_str() {
            "escape" => {
                if !self.waiting_query.is_empty() {
                    self.waiting_query.clear();
                } else {
                    self.waiting_open = false;
                }
                cx.notify();
            }
            "backspace" => {
                if ks.modifiers.platform || ks.modifiers.control {
                    self.waiting_query.clear();
                } else {
                    self.waiting_query.pop();
                }
                cx.notify();
            }
            _ => {
                if let Some(ch) = ks.key_char.as_deref() {
                    if !ks.modifiers.platform
                        && !ks.modifiers.control
                        && !ks.modifiers.alt
                        && !ch.chars().any(|c| c.is_control())
                    {
                        self.waiting_query.push_str(ch);
                        cx.notify();
                    }
                }
            }
        }
    }

    pub(super) fn handle_git_popover_key(&mut self, ev: &KeyDownEvent, cx: &mut Context<Self>) {
        let ks = &ev.keystroke;
        cx.stop_propagation();
        let is_paste = (ks.modifiers.platform || (ks.modifiers.control && !cfg!(target_os = "macos")))
            && ks.key.eq_ignore_ascii_case("v");
        if is_paste {
            if let Some(item) = cx.read_from_clipboard() {
                if let Some(text) = item.text() {
                    let clean: String = text.chars().filter(|c| !c.is_control()).collect();
                    if !clean.is_empty() {
                        self.git_popover_query.push_str(&clean);
                        cx.notify();
                    }
                }
            }
            return;
        }
        match ks.key.to_ascii_lowercase().as_str() {
            "escape" => {
                if !self.git_popover_query.is_empty() {
                    self.git_popover_query.clear();
                } else {
                    self.git_popover_open = false;
                }
                cx.notify();
            }
            "backspace" => {
                if ks.modifiers.platform || ks.modifiers.control {
                    self.git_popover_query.clear();
                } else {
                    self.git_popover_query.pop();
                }
                cx.notify();
            }
            _ => {
                if let Some(ch) = ks.key_char.as_deref() {
                    if !ks.modifiers.platform
                        && !ks.modifiers.control
                        && !ks.modifiers.alt
                        && !ch.chars().any(|c| c.is_control())
                    {
                        self.git_popover_query.push_str(ch);
                        cx.notify();
                    }
                }
            }
        }
    }

    pub(super) fn handle_session_switcher_key(&mut self, ev: &KeyDownEvent, cx: &mut Context<Self>) {
        let ks = &ev.keystroke;
        cx.stop_propagation();
        if self.config.match_action(ks) == Some(AppAction::ToggleSidebar) {
            self.session_switcher_open = false;
            self.toggle_sidebar(cx);
            return;
        }
        let is_paste = (ks.modifiers.platform || (ks.modifiers.control && !cfg!(target_os = "macos")))
            && ks.key.eq_ignore_ascii_case("v");
        if is_paste {
            if let Some(item) = cx.read_from_clipboard() {
                if let Some(text) = item.text() {
                    let clean: String = text.chars().filter(|c| !c.is_control()).collect();
                    if !clean.is_empty() {
                        self.session_switcher_query.push_str(&clean);
                        cx.notify();
                    }
                }
            }
            return;
        }
        match ks.key.to_ascii_lowercase().as_str() {
            "escape" => {
                if !self.session_switcher_query.is_empty() {
                    self.session_switcher_query.clear();
                } else {
                    self.session_switcher_open = false;
                }
                cx.notify();
            }
            "backspace" => {
                if ks.modifiers.platform || ks.modifiers.control {
                    self.session_switcher_query.clear();
                } else {
                    self.session_switcher_query.pop();
                }
                cx.notify();
            }
            _ => {
                if let Some(ch) = ks.key_char.as_deref() {
                    if !ks.modifiers.platform
                        && !ks.modifiers.control
                        && !ks.modifiers.alt
                        && !ch.chars().any(|c| c.is_control())
                    {
                        self.session_switcher_query.push_str(ch);
                        cx.notify();
                    }
                }
            }
        }
    }

    pub(super) fn handle_action_menu_key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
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
        if self.config.match_action(ks) == Some(AppAction::ActionMenu) {
            self.action_menu_open = false;
            cx.notify();
            return;
        }
        let is_paste = (ks.modifiers.platform || (ks.modifiers.control && !cfg!(target_os = "macos")))
            && ks.key.eq_ignore_ascii_case("v");
        if is_paste {
            if let Some(item) = cx.read_from_clipboard() {
                if let Some(text) = item.text() {
                    let clean: String = text.chars().filter(|c| !c.is_control()).collect();
                    if !clean.is_empty() {
                        self.action_query.push_str(&clean);
                        self.action_selected_idx = 0;
                        cx.notify();
                    }
                }
            }
            return;
        }
        match ks.key.to_ascii_lowercase().as_str() {
            "escape" => {
                if !self.action_query.is_empty() {
                    self.action_query.clear();
                    self.action_selected_idx = 0;
                } else {
                    self.action_menu_open = false;
                }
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
                if ks.modifiers.platform || ks.modifiers.control {
                    self.action_query.clear();
                } else {
                    self.action_query.pop();
                }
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

    pub(super) fn handle_settings_key(&mut self, ev: &KeyDownEvent, cx: &mut Context<Self>) {
        let ks = &ev.keystroke;
        // Shortcut conflict confirmation inside Settings -> Shortcuts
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
        // Shortcut recording inside Settings -> Shortcuts
        if let Some((target_action, replace_idx)) = self.recording_shortcut {
            cx.stop_propagation();
            if ks.key.eq_ignore_ascii_case("escape") {
                self.recording_shortcut = None;
                cx.notify();
                return;
            }
            if ks.key.eq_ignore_ascii_case("backspace")
                && !ks.modifiers.platform
                && !ks.modifiers.control
                && !ks.modifiers.alt
            {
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
        if ks.key.eq_ignore_ascii_case("escape") {
            if self.language_dropdown_open {
                self.language_dropdown_open = false;
            } else if self.editing_host_id.is_some() {
                self.editing_host_id = None;
                self.host_form = None;
                self.add_host_error = None;
            } else if self.add_host_popup.is_some() {
                self.add_host_popup = None;
                self.host_form = None;
                self.add_host_error = None;
            } else {
                self.settings_open = None;
                self.host_form = None;
                self.add_host_error = None;
            }
            cx.notify();
            cx.stop_propagation();
        }
    }

    pub(super) fn submit_add_host(&mut self, cx: &mut Context<Self>) {
        let Some(ref form) = self.host_form else {
            return;
        };
        let backend = self.add_host_backend;
        let raw_label = form.label.read(cx).text.clone();
        let raw_addr = form.address.read(cx).text.clone();
        let raw_backup = form.backup_address.read(cx).text.clone();
        let raw_pw = form.password.read(cx).text.clone();
        let raw_hops: Vec<(String, String)> = form
            .hops
            .iter()
            .map(|row| (row.host.read(cx).text.clone(), row.password.read(cx).text.clone()))
            .collect();

        let (base_addr, inline_jump) = split_inline_jump(&raw_addr);
        let mut hop_inputs = raw_hops;
        if hop_inputs.iter().all(|(h, _)| h.trim().is_empty()) {
            if let Some(j) = inline_jump {
                if !j.trim().is_empty() {
                    hop_inputs.push((j, String::new()));
                }
            }
        }
        let jump_hops = match normalize_jump_hops(&hop_inputs) {
            Ok(h) => h,
            Err(err) => {
                self.add_host_error = Some(err);
                cx.notify();
                return;
            }
        };
        let jump_host = if jump_hops.is_empty() {
            None
        } else {
            Some(
                jump_hops
                    .iter()
                    .map(|h| h.host.as_str())
                    .collect::<Vec<_>>()
                    .join(","),
            )
        };

        let backup_url: Option<String> = if raw_backup.trim().is_empty() {
            None
        } else {
            let (backup_base, backup_jump) = split_inline_jump(&raw_backup);
            match normalize_host_url_for_backend(&backup_base, backend) {
                Ok(b_norm) => {
                    let b_jump = match backup_jump {
                        Some(j) => match crate::config::normalize_jump_host(&j) {
                            Ok(norm_j) => norm_j,
                            Err(err) => {
                                self.add_host_error = Some(err);
                                cx.notify();
                                return;
                            }
                        },
                        None => None,
                    };
                    Some(crate::config::ssh_url_with_jump(&b_norm, b_jump.as_deref()))
                }
                Err(err) => {
                    self.add_host_error = Some(format!(
                        "{}: {err}",
                        self.lang().pick("Backup connection", "备用连接")
                    ));
                    cx.notify();
                    return;
                }
            }
        };

        match normalize_host_url_for_backend(&base_addr, backend) {
            Ok(url) => {
                let is_ssh = url.starts_with("ssh://");
                let backup_is_ssh = backup_url
                    .as_deref()
                    .is_some_and(|u| u.starts_with("ssh://"));
                let ssh_password = if !raw_pw.is_empty() && (is_ssh || backup_is_ssh) {
                    Some(raw_pw)
                } else {
                    None
                };
                let final_hops = if is_ssh { jump_hops } else { Vec::new() };
                let final_jump_host = if is_ssh { jump_host } else { None };
                if let Some(edit_id) = self.editing_host_id.take() {
                    let existing_icon = self
                        .snapshots
                        .iter()
                        .find(|h| h.config.id == edit_id)
                        .and_then(|h| h.config.icon.clone());
                    let mut cfg =
                        HostConfig::new_full(raw_label, url, backend, final_jump_host);
                    cfg.id = edit_id;
                    cfg.icon = existing_icon;
                    cfg.backup_url = backup_url;
                    cfg.jump_hops = final_hops;
                    cfg.ssh_password = ssh_password;
                    self.pending_install_guide_hosts.insert(cfg.id.clone());
                    self.backend.send(HostCommand::UpdateHost { config: cfg });
                } else {
                    let mut cfg =
                        HostConfig::new_full(raw_label, url, backend, final_jump_host);
                    cfg.backup_url = backup_url;
                    cfg.jump_hops = final_hops;
                    cfg.ssh_password = ssh_password;
                    self.pending_install_guide_hosts.insert(cfg.id.clone());
                    self.backend.send(HostCommand::AddHost { config: cfg });
                    self.add_host_popup = None;
                }
                self.host_form = None;
                self.add_host_error = None;
                cx.notify();
            }
            Err(err) => {
                self.add_host_error = Some(err);
                cx.notify();
            }
        }
    }

    pub(super) fn add_discovered_remote(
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
        self.pending_install_guide_hosts.insert(cfg.id.clone());
        self.backend.send(HostCommand::AddHost { config: cfg });
        cx.notify();
    }

    pub(super) fn check_pending_server_install_guides(&mut self) {
        let mut to_open: Option<ServerInstallGuideState> = None;
        for snap in self.snapshots.iter() {
            let hid = &snap.config.id;
            if snap.status == ConnStatus::Online {
                self.pending_install_guide_hosts.remove(hid);
                // Auto-close passive install guide modal when host connects; keep open if the
                // user ran the one-click SSH installer so they can see the completion log.
                if self
                    .server_install_guide
                    .as_ref()
                    .is_some_and(|g| g.host_id == *hid && g.install_task_id.is_none())
                {
                    self.server_install_guide = None;
                }
            } else if snap.status == ConnStatus::Offline
                && snap
                    .error
                    .as_deref()
                    .is_some_and(retty_core::state::host::is_server_not_installed_error)
                && self.pending_install_guide_hosts.remove(hid)
            {
                to_open = Some(ServerInstallGuideState {
                    host_id: snap.config.id.clone(),
                    host_label: snap.config.label.clone(),
                    host_url: snap.active_transport_url(),
                    backend: snap.config.backend,
                    copied_key: None,
                    install_task_id: None,
                    install_start_error: None,
                });
            }
        }
        if let Some(guide) = to_open {
            self.server_install_guide = Some(guide);
        }
    }

    pub(super) fn open_server_install_guide_for_host(
        &mut self,
        host: &HostSnapshot,
        cx: &mut Context<Self>,
    ) {
        self.server_install_guide = Some(ServerInstallGuideState {
            host_id: host.config.id.clone(),
            host_label: host.config.label.clone(),
            host_url: host.active_transport_url(),
            backend: host.config.backend,
            copied_key: None,
            install_task_id: None,
            install_start_error: None,
        });
        cx.notify();
    }

    pub(super) fn start_server_install_over_ssh(
        &mut self,
        host_id: String,
        cx: &mut Context<Self>,
    ) {
        if let Some(ref guide) = self.server_install_guide {
            if let Some(prev_id) = guide.install_task_id {
                if self
                    .backend
                    .server_install_task(prev_id)
                    .is_some_and(|s| s.running)
                {
                    return;
                }
            }
        }
        match self.backend.start_ssh_server_install(&host_id) {
            Ok(task_id) => {
                if let Some(ref mut guide) = self.server_install_guide {
                    guide.install_task_id = Some(task_id);
                    guide.install_start_error = None;
                }
            }
            Err(err) => {
                if let Some(ref mut guide) = self.server_install_guide {
                    guide.install_start_error = Some(format!("{err:#}"));
                }
            }
        }
        cx.notify();
    }

    pub(super) fn close_server_install_guide(
        &mut self,
        cancel_if_running: bool,
        cx: &mut Context<Self>,
    ) {
        if cancel_if_running {
            if let Some(task_id) = self
                .server_install_guide
                .as_ref()
                .and_then(|g| g.install_task_id)
            {
                self.backend.cancel_ssh_server_install(task_id);
            }
        }
        self.server_install_guide = None;
        cx.notify();
    }

    pub(super) fn copy_server_install_guide_cmd(
        &mut self,
        key: &'static str,
        cmd: &str,
        cx: &mut Context<Self>,
    ) {
        cx.write_to_clipboard(ClipboardItem::new_string(cmd.to_string()));
        if let Some(ref mut guide) = self.server_install_guide {
            guide.copied_key = Some(key);
        }
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_secs(2)).await;
            let _ = this.update(cx, |v, cx| {
                if let Some(ref mut guide) = v.server_install_guide {
                    if guide.copied_key == Some(key) {
                        guide.copied_key = None;
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }
}
