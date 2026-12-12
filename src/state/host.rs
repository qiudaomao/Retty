#![allow(dead_code)]
use crate::config::{urls_to_try, AppConfig, HostConfig};
use crate::rex::control::ControlClient;
use crate::rex::data::{run_block_stream, LiveTerminalState};
use crate::rex::protocol::{
    status_rank, AttachResult, BootstrapResult, ProcessResult, ProgramStatus, ProgramStatusList,
    PwdResult, RemoteHostList, SessionList, SessionSummary, SessionView, TicketResult, TitleResult,
    WindowView, SHELL_FLAVOR, TERMINAL_CREATOR, TERMINAL_SUBPROTOCOL,
};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, RwLock};
use tokio::sync::{mpsc, watch, Mutex};
use tokio::time::{sleep, Duration};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConnStatus {
    Connecting,
    Online,
    Offline,
}

#[derive(Clone, Debug, Default)]
pub struct BlockMeta {
    pub session_id: String,
    pub title: String,
    pub pwd: Option<String>,
    pub process: Option<String>,
    pub argv0: Option<String>,
    pub statuses: Vec<ProgramStatus>,
    pub exited: bool,
    pub unseen: bool,
}

impl BlockMeta {
    pub fn top_status(&self) -> Option<&ProgramStatus> {
        self.statuses
            .iter()
            .max_by_key(|s| status_rank(&s.state))
            .filter(|s| status_rank(&s.state) > 0)
    }

    pub fn task_title(&self) -> Option<&str> {
        self.statuses
            .iter()
            .find_map(|s| s.title.as_deref().filter(|t| !t.trim().is_empty()))
    }

    pub fn app(&self) -> Option<&str> {
        self.statuses
            .iter()
            .find_map(|s| s.effective_app.as_deref().or(s.app.as_deref()))
    }
}

#[derive(Clone, Debug)]
pub struct HostSnapshot {
    pub config: HostConfig,
    pub status: ConnStatus,
    pub error: Option<String>,
    pub active_url: String,
    pub sessions: Vec<SessionSummary>,
    pub views: HashMap<String, SessionView>,
    pub blocks: HashMap<String, BlockMeta>,
}

impl HostSnapshot {
    pub fn new(config: HostConfig) -> Self {
        let active_url = config.url.clone();
        Self {
            config,
            status: ConnStatus::Connecting,
            error: None,
            active_url,
            sessions: Vec::new(),
            views: HashMap::new(),
            blocks: HashMap::new(),
        }
    }
}

pub enum HostCommand {
    Reconnect { host_id: String },
    AddHost { config: HostConfig },
    RemoveHost { host_id: String },
    ImportHosts { from_host_id: String },
    NewSession { host_id: String, label: Option<String> },
    NewWindow { host_id: String, session_id: String },
    SplitBlock { host_id: String, session_id: String, anchor_block_id: String, direction: String },
    CloseBlock { host_id: String, session_id: String, block_id: String },
    CloseWindow { host_id: String, session_id: String, window_id: String },
    ZoomBlock { host_id: String, session_id: String, block_id: String },
    OwnBlock { host_id: String, session_id: String, block_id: String },
    ResizeBlock { host_id: String, session_id: String, block_id: String, cols: u16, rows: u16, cell_w: u32, cell_h: u32 },
    WriteBlock { host_id: String, session_id: String, block_id: String, text: String },
    PasteBlock { host_id: String, session_id: String, block_id: String, text: String },
    WheelBlock { host_id: String, session_id: String, block_id: String, x: u16, y: u16, delta_y: i32 },
    MoveBlock { host_id: String, session_id: String, block_id: String, anchor_block_id: String, direction: String, side: String },
    SwapBlocks { host_id: String, session_id: String, block_id: String, other_block_id: String },
    BreakPaneToNewWindow { host_id: String, session_id: String, block_id: String },
    MoveWindow { host_id: String, session_id: String, window_id: String, before_window_id: Option<String> },
    MoveSession { host_id: String, session_id: String, before_session_id: Option<String> },
}

struct RunningHost {
    client: Arc<Mutex<Option<ControlClient>>>,
    cancel: watch::Sender<bool>,
    reconnect_tx: mpsc::UnboundedSender<()>,
}

struct RunningTerminal {
    state: Arc<LiveTerminalState>,
    cancel: watch::Sender<bool>,
}

/// Central Rex client backend running on a dedicated Tokio runtime, sharing read-only snapshots
/// with the GPUI UI thread and notifying it whenever state or any terminal changes.
pub struct Backend {
    pub rt: tokio::runtime::Runtime,
    snapshots: Arc<RwLock<Vec<HostSnapshot>>>,
    running_hosts: Arc<Mutex<HashMap<String, RunningHost>>>,
    terminals: Arc<std::sync::Mutex<HashMap<(String, String), RunningTerminal>>>,
    cmd_tx: mpsc::UnboundedSender<HostCommand>,
    pub ui_notify_rx: async_channel::Receiver<()>,
    ui_notify_tx: async_channel::Sender<()>,
    default_colors: Arc<RwLock<(u32, u32, u32)>>,
}

impl Backend {
    pub fn start(initial_config: AppConfig, default_colors: (u32, u32, u32)) -> Arc<Self> {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .worker_threads(4)
            .thread_name("retty-io")
            .build()
            .expect("create tokio runtime");

        let (ui_notify_tx, ui_notify_rx) = async_channel::bounded(16);
        let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel();

        let initial_snaps: Vec<HostSnapshot> = initial_config
            .hosts
            .iter()
            .cloned()
            .map(HostSnapshot::new)
            .collect();

        let backend = Arc::new(Self {
            rt,
            snapshots: Arc::new(RwLock::new(initial_snaps)),
            running_hosts: Arc::new(Mutex::new(HashMap::new())),
            terminals: Arc::new(std::sync::Mutex::new(HashMap::new())),
            cmd_tx,
            ui_notify_rx,
            ui_notify_tx,
            default_colors: Arc::new(RwLock::new(default_colors)),
        });

        // Start host connection loops
        for cfg in initial_config.hosts {
            backend.spawn_host_loop(cfg);
        }

        // Command dispatcher loop: input/resize commands execute sequentially in FIFO order so
        // keystrokes, mouse events, wheel ticks, and own+resize never race or reorder.
        let b = backend.clone();
        backend.rt.spawn(async move {
            while let Some(cmd) = cmd_rx.recv().await {
                let ordered = matches!(
                    cmd,
                    HostCommand::WriteBlock { .. }
                        | HostCommand::PasteBlock { .. }
                        | HostCommand::WheelBlock { .. }
                        | HostCommand::OwnBlock { .. }
                        | HostCommand::ResizeBlock { .. }
                );
                if ordered {
                    b.handle_command(cmd).await;
                } else {
                    let b2 = b.clone();
                    tokio::spawn(async move {
                        b2.handle_command(cmd).await;
                    });
                }
            }
        });

        backend
    }

    pub fn notify_ui(&self) {
        let _ = self.ui_notify_tx.try_send(());
    }

    pub fn snapshots(&self) -> Vec<HostSnapshot> {
        self.snapshots.read().map(|s| s.clone()).unwrap_or_default()
    }

    pub fn send(&self, cmd: HostCommand) {
        let _ = self.cmd_tx.send(cmd);
    }

    pub fn set_default_colors(&self, fg: u32, bg: u32, cursor: u32) {
        if let Ok(mut c) = self.default_colors.write() {
            *c = (fg, bg, cursor);
        }
        if let Ok(terms) = self.terminals.lock() {
            for rt in terms.values() {
                if let Ok(mut vt) = rt.state.vt.lock() {
                    vt.set_default_colors(fg, bg, cursor);
                }
                rt.state.rerender();
            }
        }
        self.notify_ui();
    }

    /// Return (or lazily start) the live `libghostty-vt` stream for `(host_id, session_id, block_id)`.
    pub fn ensure_terminal(&self, host_id: &str, session_id: &str, block_id: &str) -> Arc<LiveTerminalState> {
        let key = (host_id.to_string(), block_id.to_string());
        if let Ok(map) = self.terminals.lock() {
            if let Some(existing) = map.get(&key) {
                return existing.state.clone();
            }
        }

        let colors = self.default_colors.read().map(|c| *c).unwrap_or((0xE6E8EC, 0x17181B, 0x5B9BF8));
        let state = LiveTerminalState::new(100, 32, colors.0, colors.1, colors.2);
        let (cancel_tx, cancel_rx) = watch::channel(false);

        if let Ok(mut map) = self.terminals.lock() {
            if let Some(existing) = map.get(&key) {
                return existing.state.clone();
            }
            map.insert(key.clone(), RunningTerminal { state: state.clone(), cancel: cancel_tx });
        }

        // Forward terminal dirty notifications to GPUI
        let mut dirty_rx = state.dirty.subscribe();
        let notify = self.ui_notify_tx.clone();
        let mut cancel_notify = cancel_rx.clone();
        self.rt.spawn(async move {
            loop {
                tokio::select! {
                    res = dirty_rx.changed() => {
                        if res.is_err() { break; }
                        let _ = notify.try_send(());
                    }
                    _ = cancel_notify.changed() => break,
                }
            }
        });

        // Spawn the Rex data stream task
        let host_id_s = host_id.to_string();
        let sid_s = session_id.to_string();
        let bid_s = block_id.to_string();
        let base_url = self
            .snapshots()
            .into_iter()
            .find(|h| h.config.id == host_id_s)
            .map(|h| h.active_url)
            .unwrap_or_else(|| "local://".to_string());
        let running_hosts = self.running_hosts.clone();
        let st_clone = state.clone();

        self.rt.spawn(async move {
            run_block_stream(
                base_url,
                st_clone,
                colors,
                move || {
                    let rh = running_hosts.clone();
                    let hid = host_id_s.clone();
                    let sid = sid_s.clone();
                    let bid = bid_s.clone();
                    async move {
                        let client = {
                            let guard = rh.lock().await;
                            let entry = guard.get(&hid).ok_or_else(|| anyhow::anyhow!("unknown host"))?;
                            let c = entry.client.lock().await.clone();
                            c.ok_or_else(|| anyhow::anyhow!("host offline"))?
                        };
                        let res: TicketResult = client
                            .call_as(
                                "data.connect",
                                Some(json!({
                                    "session_id": sid,
                                    "block_id": bid,
                                    "data_ref_id": "terminal",
                                    "subprotocol": TERMINAL_SUBPROTOCOL,
                                })),
                            )
                            .await?;
                        Ok(res.ticket)
                    }
                },
                cancel_rx,
            )
            .await;
        });

        state
    }

    pub fn drop_terminal(&self, host_id: &str, block_id: &str) {
        let key = (host_id.to_string(), block_id.to_string());
        if let Ok(mut map) = self.terminals.lock() {
            if let Some(rt) = map.remove(&key) {
                let _ = rt.cancel.send(true);
            }
        }
    }

    pub fn mark_seen(&self, host_id: &str, block_id: &str) {
        let mut changed = false;
        if let Ok(mut snaps) = self.snapshots.write() {
            if let Some(h) = snaps.iter_mut().find(|h| h.config.id == host_id) {
                if let Some(b) = h.blocks.get_mut(block_id) {
                    if b.unseen {
                        b.unseen = false;
                        changed = true;
                    }
                }
            }
        }
        if changed {
            self.notify_ui();
        }
    }

    fn spawn_host_loop(self: &Arc<Self>, config: HostConfig) {
        let b = self.clone();
        let host_id = config.id.clone();
        let (cancel_tx, mut cancel_rx) = watch::channel(false);
        let (reconnect_tx, mut reconnect_rx) = mpsc::unbounded_channel();
        let client_slot: Arc<Mutex<Option<ControlClient>>> = Arc::new(Mutex::new(None));

        let rh = self.running_hosts.clone();
        let slot_for_map = client_slot.clone();
        let hid_map = host_id.clone();
        self.rt.spawn(async move {
            rh.lock().await.insert(
                hid_map,
                RunningHost {
                    client: slot_for_map,
                    cancel: cancel_tx,
                    reconnect_tx,
                },
            );

            let candidates = urls_to_try(&config.url);
            let mut url_idx = 0usize;
            let mut answered = false;
            let mut reconnect_token: Option<String> = None;
            let mut attempts = 0u32;

            loop {
                if *cancel_rx.borrow() {
                    break;
                }
                let url = candidates[url_idx % candidates.len()].clone();
                b.update_host(&host_id, |h| {
                    h.status = ConnStatus::Connecting;
                    h.active_url = url.clone();
                });

                match ControlClient::connect(&url, reconnect_token.as_deref()).await {
                    Ok((client, mut ev_rx, mut closed_rx)) => {
                        answered = true;
                        if let Some(tok) = client.welcome.reconnect_token.clone() {
                            reconnect_token = Some(tok);
                        }
                        *client_slot.lock().await = Some(client.clone());

                        // Bootstrap sessions
                        let boot_res = async {
                            let list: SessionList = client.call_as("session.list", None).await?;
                            let ids: Vec<String> = list.sessions.iter().map(|s| s.session_id.clone()).collect();
                            let boot: BootstrapResult = client
                                .call_as(
                                    "session.bootstrap",
                                    Some(json!({
                                        "event_scope": "session",
                                        "attach_session_ids": ids,
                                    })),
                                )
                                .await?;
                            Ok::<BootstrapResult, anyhow::Error>(boot)
                        }
                        .await;

                        match boot_res {
                            Ok(boot) => {
                                attempts = 0;
                                let sessions: Vec<SessionSummary> =
                                    boot.attached_sessions.iter().map(|a| a.session.clone()).collect();
                                let views: HashMap<String, SessionView> = boot
                                    .attached_sessions
                                    .iter()
                                    .map(|a| (a.session.session_id.clone(), a.view.clone()))
                                    .collect();
                                let view_list: Vec<SessionView> = views.values().cloned().collect();
                                b.update_host(&host_id, |h| {
                                    h.status = ConnStatus::Online;
                                    h.error = None;
                                    h.sessions = sessions;
                                    h.views = views;
                                });
                                for v in view_list {
                                    b.spawn_refresh_meta(host_id.clone(), client.clone(), v, true);
                                }
                            }
                            Err(e) => {
                                b.update_host(&host_id, |h| {
                                    h.status = ConnStatus::Offline;
                                    h.error = Some(e.to_string());
                                });
                                client.close();
                                *client_slot.lock().await = None;
                                let wait = Duration::from_millis((500u64 << attempts.min(5)).min(15_000));
                                attempts += 1;
                                tokio::select! {
                                    _ = sleep(wait) => continue,
                                    _ = reconnect_rx.recv() => { attempts = 0; continue; }
                                    _ = cancel_rx.changed() => break,
                                }
                            }
                        }

                        // Event loop until closed or cancelled
                        let close_reason = loop {
                            tokio::select! {
                                Some(ev) = ev_rx.recv() => {
                                    b.handle_event(&host_id, &client, ev.payload).await;
                                }
                                reason = &mut closed_rx => {
                                    break reason.unwrap_or_else(|_| "disconnected".into());
                                }
                                Some(()) = reconnect_rx.recv() => {
                                    client.close();
                                    break "reconnecting".into();
                                }
                                _ = cancel_rx.changed() => {
                                    client.close();
                                    return;
                                }
                            }
                        };

                        *client_slot.lock().await = None;
                        b.update_host(&host_id, |h| {
                            h.status = ConnStatus::Offline;
                            h.error = Some(close_reason);
                        });
                    }
                    Err(e) => {
                        if !answered && candidates.len() > 1 {
                            url_idx = (url_idx + 1) % candidates.len();
                        }
                        b.update_host(&host_id, |h| {
                            h.status = ConnStatus::Offline;
                            h.error = Some(e.to_string());
                        });
                    }
                }

                let wait = Duration::from_millis((500u64 << attempts.min(5)).min(15_000));
                attempts += 1;
                tokio::select! {
                    _ = sleep(wait) => {}
                    _ = reconnect_rx.recv() => { attempts = 0; }
                    _ = cancel_rx.changed() => break,
                }
            }
        });
    }

    fn update_host(&self, host_id: &str, f: impl FnOnce(&mut HostSnapshot)) {
        if let Ok(mut snaps) = self.snapshots.write() {
            if let Some(h) = snaps.iter_mut().find(|h| h.config.id == host_id) {
                f(h);
            }
        }
        self.notify_ui();
    }

    async fn handle_event(self: &Arc<Self>, host_id: &str, client: &ControlClient, ev: Value) {
        let Some(ev_type) = ev.get("type").and_then(|v| v.as_str()) else {
            return;
        };
        let payload = ev.get("payload").cloned().unwrap_or_else(|| json!({}));
        match ev_type {
            "session_created" => {
                if let Some(s_val) = payload.get("session") {
                    if let Ok(s) = serde_json::from_value::<SessionSummary>(s_val.clone()) {
                        let sid = s.session_id.clone();
                        self.update_host(host_id, |h| {
                            if !h.sessions.iter().any(|x| x.session_id == sid) {
                                h.sessions.push(s);
                            }
                        });
                        if let Ok(attached) = client
                            .call_as::<AttachResult>("session.attach", Some(json!({ "session_id": sid })))
                            .await
                        {
                            let v = attached.view;
                            self.update_host(host_id, |h| {
                                h.views.insert(sid.clone(), v.clone());
                            });
                            self.spawn_refresh_meta(host_id.to_string(), client.clone(), v, false);
                        }
                    }
                }
            }
            "session_destroyed" => {
                if let Some(sid) = payload.get("session_id").and_then(|v| v.as_str()) {
                    let mut gone_blocks = Vec::new();
                    self.update_host(host_id, |h| {
                        h.sessions.retain(|s| s.session_id != sid);
                        h.views.remove(sid);
                        h.blocks.retain(|bid, m| {
                            if m.session_id == sid {
                                gone_blocks.push(bid.clone());
                                false
                            } else {
                                true
                            }
                        });
                    });
                    for bid in gone_blocks {
                        self.drop_terminal(host_id, &bid);
                    }
                }
            }
            "session_moved" => {
                if let Ok(list) = client.call_as::<SessionList>("session.list", None).await {
                    self.update_host(host_id, |h| {
                        h.sessions = list.sessions;
                    });
                }
            }
            "session_event" => {
                let Some(sid) = payload.get("session_id").and_then(|v| v.as_str()) else { return };
                let Some(inner) = payload.get("event") else { return };
                let inner_type = inner.get("type").and_then(|v| v.as_str()).unwrap_or("");
                let inner_p = inner.get("payload").cloned().unwrap_or_else(|| json!({}));
                match inner_type {
                    "session_view_changed" => {
                        let rev = inner_p.get("revision").and_then(|v| v.as_i64()).unwrap_or(0);
                        let held = self
                            .snapshots()
                            .into_iter()
                            .find(|h| h.config.id == host_id)
                            .and_then(|h| h.views.get(sid).map(|v| v.revision))
                            .unwrap_or(-1);
                        if rev > held {
                            if let Ok(view) = client
                                .call_as::<SessionView>("session.view", Some(json!({ "session_id": sid })))
                                .await
                            {
                                let v_clone = view.clone();
                                self.update_host(host_id, |h| {
                                    if h.views.get(sid).map(|v| v.revision).unwrap_or(-1) < view.revision {
                                        h.views.insert(sid.to_string(), view);
                                    }
                                });
                                self.spawn_refresh_meta(host_id.to_string(), client.clone(), v_clone, false);
                            }
                        }
                    }
                    "session_label_changed" => {
                        if let Some(label) = inner_p.get("label").and_then(|v| v.as_str()) {
                            self.update_host(host_id, |h| {
                                for s in &mut h.sessions {
                                    if s.session_id == sid {
                                        s.label = label.to_string();
                                    }
                                }
                            });
                        }
                    }
                    "block_closed" => {
                        if let Some(bid) = inner_p.get("block_id").and_then(|v| v.as_str()) {
                            self.update_host(host_id, |h| {
                                h.blocks.remove(bid);
                            });
                            self.drop_terminal(host_id, bid);
                        }
                    }
                    "block_event" => {
                        self.handle_block_event(host_id, sid, &inner_p);
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    fn handle_block_event(&self, host_id: &str, sid: &str, p: &Value) {
        let Some(bid) = p.get("block_id").and_then(|v| v.as_str()) else { return };
        if p.get("creator_name").and_then(|v| v.as_str()) != Some(TERMINAL_CREATOR) {
            return;
        }
        let name = p.get("name").and_then(|v| v.as_str()).unwrap_or("");
        let data = p.get("payload").cloned().unwrap_or_else(|| json!({}));
        self.update_host(host_id, |h| {
            let meta = h.blocks.entry(bid.to_string()).or_insert_with(|| BlockMeta {
                session_id: sid.to_string(),
                ..Default::default()
            });
            match name {
                "title_changed" => {
                    meta.title = data.get("title").and_then(|v| v.as_str()).unwrap_or("").to_string();
                }
                "pwd_changed" => {
                    meta.pwd = data.get("pwd").and_then(|v| v.as_str()).map(String::from);
                }
                "process_changed" => {
                    let fg = data.get("foreground");
                    meta.process = fg.and_then(|o| o.get("name")).and_then(|v| v.as_str()).map(String::from);
                    meta.argv0 = fg.and_then(|o| o.get("argv0")).and_then(|v| v.as_str()).map(String::from);
                    meta.exited = false;
                }
                "child_exited" => {
                    meta.exited = true;
                }
                "program_status_changed" => {
                    if let Some(rec_v) = data.get("record") {
                        if let Ok(rec) = serde_json::from_value::<ProgramStatus>(rec_v.clone()) {
                            let id = rec.id.clone();
                            let urgent = matches!(rec.state.as_str(), "blocked" | "error" | "done");
                            meta.statuses.retain(|r| r.id != id);
                            meta.statuses.push(rec);
                            meta.statuses.sort_by(|a, b| a.id.cmp(&b.id));
                            if urgent {
                                meta.unseen = true;
                            }
                        }
                    }
                }
                "program_status_removed" => {
                    if let Some(arr) = data.get("ids").and_then(|v| v.as_array()) {
                        let gone: HashSet<String> =
                            arr.iter().filter_map(|v| v.as_str().map(String::from)).collect();
                        meta.statuses.retain(|r| {
                            let key = r.id.as_deref().unwrap_or("");
                            !gone.contains(key)
                        });
                    }
                }
                "bell" | "desktop_notification" => {
                    meta.unseen = true;
                }
                _ => {}
            }
        });
    }

    fn spawn_refresh_meta(
        self: &Arc<Self>,
        host_id: String,
        client: ControlClient,
        view: SessionView,
        all: bool,
    ) {
        let Some(sid) = view.session_id.clone() else { return };
        let existing: HashSet<String> = self
            .snapshots()
            .into_iter()
            .find(|h| h.config.id == host_id)
            .map(|h| h.blocks.keys().cloned().collect())
            .unwrap_or_default();

        let bids: Vec<String> = view
            .windows
            .iter()
            .flat_map(|w| w.terminal_blocks())
            .map(|b| b.block_id.clone())
            .filter(|id| all || !existing.contains(id))
            .collect();
        if bids.is_empty() {
            return;
        }
        let b = self.clone();
        self.rt.spawn(async move {
            for bid in bids {
                let payload = json!({ "session_id": sid, "block_id": bid });
                let m_title = format!("{TERMINAL_CREATOR}.title");
                let m_pwd = format!("{TERMINAL_CREATOR}.pwd");
                let m_proc = format!("{TERMINAL_CREATOR}.process");
                let m_status = format!("{TERMINAL_CREATOR}.program_status");
                let (title_r, pwd_r, proc_r, st_r) = tokio::join!(
                    client.call_as::<TitleResult>(&m_title, Some(payload.clone())),
                    client.call_as::<PwdResult>(&m_pwd, Some(payload.clone())),
                    client.call_as::<ProcessResult>(&m_proc, Some(payload.clone())),
                    client.call_as::<ProgramStatusList>(&m_status, Some(payload)),
                );
                b.update_host(&host_id, |h| {
                    let meta = h.blocks.entry(bid.clone()).or_insert_with(|| BlockMeta {
                        session_id: sid.clone(),
                        ..Default::default()
                    });
                    if let Ok(t) = title_r {
                        meta.title = t.title;
                    }
                    if let Ok(p) = pwd_r {
                        meta.pwd = p.pwd;
                    }
                    if let Ok(pr) = proc_r {
                        meta.process = pr.foreground.as_ref().map(|f| f.name.clone());
                        meta.argv0 = pr.foreground.and_then(|f| f.argv0);
                    }
                    if let Ok(st) = st_r {
                        meta.statuses = st.records;
                    }
                });
            }
        });
    }

    async fn client_for(&self, host_id: &str) -> Option<ControlClient> {
        let guard = self.running_hosts.lock().await;
        let rh = guard.get(host_id)?;
        let c = rh.client.lock().await.clone();
        c
    }

    async fn handle_command(self: &Arc<Self>, cmd: HostCommand) {
        match cmd {
            HostCommand::Reconnect { host_id } => {
                if let Some(rh) = self.running_hosts.lock().await.get(&host_id) {
                    let _ = rh.reconnect_tx.send(());
                }
            }
            HostCommand::AddHost { config } => {
                let mut added = false;
                if let Ok(mut snaps) = self.snapshots.write() {
                    if !snaps.iter().any(|h| h.config.url.eq_ignore_ascii_case(&config.url)) {
                        snaps.push(HostSnapshot::new(config.clone()));
                        added = true;
                    }
                }
                if added {
                    self.persist_hosts();
                    self.spawn_host_loop(config);
                    self.notify_ui();
                }
            }
            HostCommand::RemoveHost { host_id } => {
                if let Some(rh) = self.running_hosts.lock().await.remove(&host_id) {
                    let _ = rh.cancel.send(true);
                }
                if let Ok(mut snaps) = self.snapshots.write() {
                    snaps.retain(|h| h.config.id != host_id);
                }
                self.persist_hosts();
                self.notify_ui();
            }
            HostCommand::ImportHosts { from_host_id } => {
                if let Some(c) = self.client_for(&from_host_id).await {
                    if let Ok(list) = c.call_as::<RemoteHostList>("hosts.list", None).await {
                        for remote in list.hosts {
                            if remote.endpoints.is_empty() {
                                continue;
                            }
                            let normalized: Vec<String> = remote
                                .endpoints
                                .iter()
                                .filter_map(|e| crate::config::normalize_host_url(e).ok())
                                .collect();
                            // Prefer https/http, fall back to ssh:// (just like Chompy!)
                            let picked = normalized
                                .iter()
                                .find(|u| u.starts_with("https://") || u.starts_with("http://"))
                                .or_else(|| normalized.first())
                                .cloned();
                            if let Some(url) = picked {
                                let cfg = HostConfig {
                                    id: uuid::Uuid::new_v4().to_string(),
                                    label: remote.label,
                                    url,
                                    icon: remote.icon,
                                };
                                self.send(HostCommand::AddHost { config: cfg });
                            }
                        }
                    }
                }
            }
            HostCommand::NewSession { host_id, label } => {
                if let Some(c) = self.client_for(&host_id).await {
                    let mut p = json!({
                        "initial_windows": [{ "layout": { "block": { "flavor": SHELL_FLAVOR } } }]
                    });
                    if let Some(lbl) = label.filter(|s| !s.trim().is_empty()) {
                        p["label"] = Value::String(lbl);
                    }
                    let _ = c.call("session.create", Some(p)).await;
                }
            }
            HostCommand::NewWindow { host_id, session_id } => {
                if let Some(c) = self.client_for(&host_id).await {
                    let _ = c
                        .call(
                            "session.new_window",
                            Some(json!({
                                "session_id": session_id,
                                "focus": true,
                                "layout": { "block": { "flavor": SHELL_FLAVOR } }
                            })),
                        )
                        .await;
                }
            }
            HostCommand::SplitBlock { host_id, session_id, anchor_block_id, direction } => {
                if let Some(c) = self.client_for(&host_id).await {
                    let _ = c
                        .call(
                            "session.new_split",
                            Some(json!({
                                "session_id": session_id,
                                "anchor_id": anchor_block_id,
                                "direction": direction,
                                "side": "after",
                                "layout": { "block": { "flavor": SHELL_FLAVOR } }
                            })),
                        )
                        .await;
                }
            }
            HostCommand::CloseBlock { host_id, session_id, block_id } => {
                if let Some(c) = self.client_for(&host_id).await {
                    let _ = c
                        .call("block.close", Some(json!({ "session_id": session_id, "block_id": block_id })))
                        .await;
                }
            }
            HostCommand::CloseWindow { host_id, session_id, window_id } => {
                if let Some(c) = self.client_for(&host_id).await {
                    let _ = c
                        .call("session.close_window", Some(json!({ "session_id": session_id, "window_id": window_id })))
                        .await;
                }
            }
            HostCommand::ZoomBlock { host_id, session_id, block_id } => {
                if let Some(c) = self.client_for(&host_id).await {
                    let _ = c
                        .call("session.zoom_block", Some(json!({ "session_id": session_id, "block_id": block_id })))
                        .await;
                }
            }
            HostCommand::OwnBlock { host_id, session_id, block_id } => {
                if let Some(c) = self.client_for(&host_id).await {
                    let _ = c
                        .call(
                            "session.own_block",
                            Some(json!({ "session_id": session_id, "block_ids": [block_id], "mode": "take" })),
                        )
                        .await;
                }
            }
            HostCommand::ResizeBlock { host_id, session_id, block_id, cols, rows, cell_w, cell_h } => {
                if let Some(c) = self.client_for(&host_id).await {
                    let _ = c
                        .call(
                            "session.own_block",
                            Some(json!({ "session_id": session_id, "block_ids": [block_id], "mode": "take" })),
                        )
                        .await;
                    let _ = c
                        .call(
                            &format!("{TERMINAL_CREATOR}.resize"),
                            Some(json!({
                                "session_id": session_id,
                                "block_id": block_id,
                                "args": {
                                    "columns": cols,
                                    "rows": rows,
                                    "cell_width_px": cell_w,
                                    "cell_height_px": cell_h,
                                }
                            })),
                        )
                        .await;
                }
            }
            HostCommand::WriteBlock { host_id, session_id, block_id, text } => {
                if let Some(c) = self.client_for(&host_id).await {
                    let _ = c
                        .call(
                            &format!("{TERMINAL_CREATOR}.write"),
                            Some(json!({
                                "session_id": session_id,
                                "block_id": block_id,
                                "args": { "data": text }
                            })),
                        )
                        .await;
                }
            }
            HostCommand::PasteBlock { host_id, session_id, block_id, text } => {
                if let Some(c) = self.client_for(&host_id).await {
                    let _ = c
                        .call(
                            "block.event",
                            Some(json!({
                                "session_id": session_id,
                                "block_id": block_id,
                                "event": { "type": "paste", "payload": { "text": text } }
                            })),
                        )
                        .await;
                }
            }
            HostCommand::WheelBlock { host_id, session_id, block_id, x, y, delta_y } => {
                if let Some(c) = self.client_for(&host_id).await {
                    let _ = c
                        .call(
                            "block.event",
                            Some(json!({
                                "session_id": session_id,
                                "block_id": block_id,
                                "event": {
                                    "type": "wheel",
                                    "payload": {
                                        "x": x,
                                        "y": y,
                                        "delta_y": delta_y,
                                        "delta_mode": "line",
                                    }
                                }
                            })),
                        )
                        .await;
                }
            }
            HostCommand::MoveBlock { host_id, session_id, block_id, anchor_block_id, direction, side } => {
                if let Some(c) = self.client_for(&host_id).await {
                    let _ = c
                        .call(
                            "session.move_block",
                            Some(json!({
                                "session_id": session_id,
                                "block_id": block_id,
                                "anchor_block_id": anchor_block_id,
                                "direction": direction,
                                "side": side,
                            })),
                        )
                        .await;
                }
            }
            HostCommand::SwapBlocks { host_id, session_id, block_id, other_block_id } => {
                if let Some(c) = self.client_for(&host_id).await {
                    let _ = c
                        .call(
                            "session.swap_blocks",
                            Some(json!({
                                "session_id": session_id,
                                "block_id": block_id,
                                "other_block_id": other_block_id,
                            })),
                        )
                        .await;
                }
            }
            HostCommand::BreakPaneToNewWindow { host_id, session_id, block_id } => {
                if let Some(c) = self.client_for(&host_id).await {
                    if let Ok(created) = c
                        .call(
                            "session.new_window",
                            Some(json!({
                                "session_id": session_id,
                                "focus": true,
                                "layout": { "block": { "flavor": SHELL_FLAVOR } }
                            })),
                        )
                        .await
                    {
                        if let Some(placeholder) = created
                            .get("block_ids")
                            .and_then(|v| v.as_array())
                            .and_then(|a| a.first())
                            .and_then(|v| v.as_str())
                        {
                            let moved = c
                                .call(
                                    "session.move_block",
                                    Some(json!({
                                        "session_id": session_id,
                                        "block_id": block_id,
                                        "anchor_block_id": placeholder,
                                        "direction": "horizontal",
                                        "side": "after",
                                    })),
                                )
                                .await;
                            let _ = c
                                .call("block.close", Some(json!({ "session_id": session_id, "block_id": placeholder })))
                                .await;
                            let _ = moved;
                        }
                    }
                }
            }
            HostCommand::MoveWindow { host_id, session_id, window_id, before_window_id } => {
                if let Some(c) = self.client_for(&host_id).await {
                    let mut p = json!({ "session_id": session_id, "window_id": window_id });
                    if let Some(before) = before_window_id {
                        p["before_window_id"] = Value::String(before);
                    }
                    let _ = c.call("session.move_window", Some(p)).await;
                }
            }
            HostCommand::MoveSession { host_id, session_id, before_session_id } => {
                if let Some(c) = self.client_for(&host_id).await {
                    let mut p = json!({ "session_id": session_id });
                    if let Some(before) = before_session_id {
                        p["before_session_id"] = Value::String(before);
                    }
                    let _ = c.call("session.move", Some(p)).await;
                }
            }
        }
    }

    fn persist_hosts(&self) {
        let mut cfg = AppConfig::load();
        cfg.hosts = self.snapshots().into_iter().map(|h| h.config).collect();
        let _ = cfg.save();
    }
}

/// Helper: pick the representative block for a window (most urgent agent, else focused, else first).
pub fn representative_block(win: &WindowView, blocks: &HashMap<String, BlockMeta>) -> Option<String> {
    let ids: Vec<&str> = win.terminal_blocks().into_iter().map(|b| b.block_id.as_str()).collect();
    let urgent = ids
        .iter()
        .max_by_key(|&&id| blocks.get(id).and_then(|m| m.top_status()).map(|s| status_rank(&s.state)).unwrap_or(0))
        .copied();
    let urgent_rank = urgent
        .and_then(|id| blocks.get(id))
        .and_then(|m| m.top_status())
        .map(|s| status_rank(&s.state))
        .unwrap_or(0);
    if urgent_rank >= 3 {
        return urgent.map(String::from);
    }
    win.focused_block_id
        .as_deref()
        .filter(|id| ids.contains(id))
        .or_else(|| ids.first().copied())
        .map(String::from)
}

pub fn pretty_path(pwd: Option<&str>) -> Option<String> {
    let raw = pwd?.trim();
    if raw.is_empty() {
        return None;
    }
    let mut path = if let Some(rest) = raw.strip_prefix("file://") {
        format!("/{}", rest.split_once('/').map(|(_, p)| p).unwrap_or(""))
    } else {
        raw.to_string()
    };
    if let Some(rest) = path.strip_prefix("/Users/") {
        if let Some((_, sub)) = rest.split_once('/') {
            path = format!("~/{sub}");
        } else {
            path = "~".to_string();
        }
    } else if let Some(rest) = path.strip_prefix("/home/") {
        if let Some((_, sub)) = rest.split_once('/') {
            path = format!("~/{sub}");
        } else {
            path = "~".to_string();
        }
    }
    Some(path)
}

pub fn program_name(meta: Option<&BlockMeta>) -> String {
    let Some(m) = meta else { return String::new() };
    if let Some(app) = m.app().filter(|a| !a.is_empty()) {
        return app.to_ascii_lowercase();
    }
    let proc = m.process.as_deref().unwrap_or("").to_ascii_lowercase();
    let argv0 = m
        .argv0
        .as_deref()
        .and_then(|a| a.rsplit('/').next())
        .map(|a| a.trim_start_matches('-').to_ascii_lowercase())
        .unwrap_or_default();
    let shells = ["zsh", "bash", "fish", "sh", "nu", "pwsh", "cmd", "login"];
    if !argv0.is_empty() && argv0 != proc && !shells.contains(&proc.as_str()) {
        argv0
    } else {
        proc
    }
}

pub fn display_program(meta: Option<&BlockMeta>) -> String {
    match program_name(meta).as_str() {
        "claude" | "claude-code" => "Claude".into(),
        "codex" => "Codex".into(),
        "opencode" => "OpenCode".into(),
        "gemini" => "Gemini".into(),
        "nvim" => "Neovim".into(),
        "vim" => "Vim".into(),
        "python" | "python3" => "Python".into(),
        "node" => "Node".into(),
        other => other.to_string(),
    }
}

pub fn block_title(meta: Option<&BlockMeta>) -> String {
    let Some(m) = meta else { return "Terminal".into() };
    if let Some(t) = m.task_title() {
        return t.to_string();
    }
    let title = m.title.trim();
    if !title.is_empty() {
        return title.to_string();
    }
    let prog = display_program(Some(m));
    if !prog.is_empty() {
        if let Some(dir) = pretty_path(m.pwd.as_deref()) {
            return format!("{prog} {dir}");
        }
        return prog;
    }
    "Terminal".into()
}

pub fn window_title(win: &WindowView, meta: Option<&BlockMeta>) -> String {
    let label = win
        .label
        .as_deref()
        .filter(|l| !l.trim().is_empty() && !l.starts_with("Window "));
    if let Some(t) = meta.and_then(|m| m.task_title()) {
        return t.to_string();
    }
    let from_block = block_title(meta);
    if let Some(l) = label {
        if from_block == "Terminal" || from_block.eq_ignore_ascii_case(&display_program(meta)) {
            return l.to_string();
        }
    }
    if from_block != "Terminal" {
        from_block
    } else {
        label.unwrap_or("Terminal").to_string()
    }
}
