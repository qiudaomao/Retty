use crate::rex::protocol::TERMINAL_SUBPROTOCOL;
use crate::rex::stream::{decode_reply, encode_hello, encode_resume, reject_reason_text, DataReply, StreamChunk, TerminalStreamParser};
use crate::rex::transport::connect_ws;
use crate::vt::{RenderedFrame, VtTerminal};
use anyhow::Result;
use futures_util::{SinkExt, StreamExt};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::{mpsc, watch};
use tokio::time::{sleep, sleep_until, Duration, Instant};
use tokio_tungstenite::tungstenite::{protocol::CloseFrame, Bytes, Message};

/// Target frame pacing interval (~60 fps) when coalescing high-throughput terminal bursts.
/// Idle output still renders with 0 ms latency.
pub(crate) const STREAM_FRAME_INTERVAL: Duration = Duration::from_millis(16);
/// Safety timeout (matching Ghostty/Kitty) in case a program forgets to clear DEC Mode 2026.
pub(crate) const SYNC_OUTPUT_HOLD_TIMEOUT: Duration = Duration::from_millis(1000);
/// Upper bound on immediately queued packets drained before checking timers/control messages.
/// Sized to absorb a full 15 MB HiDPI Kitty Graphics frame (`terminal-browser`) in a single batch.
pub(crate) const STREAM_DRAIN_MAX_PACKETS: usize = 512;
pub(crate) const STREAM_DRAIN_MAX_BYTES: usize = 16 * 1024 * 1024;
/// Safety timeout while holding rendering across multi-chunk Kitty Graphics uploads (`m=1`..`m=0`).
pub(crate) const KITTY_TRANSFER_HOLD_TIMEOUT: Duration = Duration::from_millis(250);
/// Grace window on alt-screen to bridge `a=d` -> `a=T` frame swaps (e.g. `terminal-browser`)
/// without flashing an empty black/white frame between consecutive images.
pub(crate) const KITTY_SWAP_GRACE_TIMEOUT: Duration = Duration::from_millis(120);

/// Coalesces rapid VT output bursts to display refresh cadence while respecting
/// DEC Mode 2026 (Synchronized Output), multi-chunk Kitty Graphics transfers, and
/// alt-screen Kitty frame swaps.
#[derive(Default)]
pub(crate) struct RenderPacer {
    last_render: Option<Instant>,
    pending: bool,
    hold_started: Option<Instant>,
    last_rendered_hold_gen: u64,
    captured_frame_waiting: bool,
    kitty_transfer_started: Option<Instant>,
    kitty_blank_since: Option<Instant>,
}

impl RenderPacer {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn reset(&mut self) {
        *self = Self::default();
    }

    fn query_vt_state(state: &LiveTerminalState) -> (bool, u64, bool, bool) {
        state
            .vt
            .lock()
            .map(|vt| {
                (
                    vt.is_render_held(),
                    vt.render_hold_gen(),
                    vt.is_kitty_transfer_active(),
                    vt.is_alt_screen(),
                )
            })
            .unwrap_or((false, 0, false, false))
    }

    /// Render the current VT frame into `state.frame`, optionally holding the previous frame
    /// for up to `KITTY_SWAP_GRACE_TIMEOUT` when an alt-screen Kitty image temporarily disappears
    /// between `a=d` (delete old frame) and `a=T` (transmit next frame).
    /// Returns `true` if `state.frame` was updated, or `false` if deferred by swap grace.
    fn commit_render(
        &mut self,
        state: &LiveTerminalState,
        now: Instant,
        alt_screen: bool,
        allow_kitty_swap_grace: bool,
    ) -> bool {
        if !allow_kitty_swap_grace || !alt_screen {
            self.kitty_blank_since = None;
            state.rerender();
            return true;
        }
        let candidate = {
            let prev_images = state
                .frame
                .lock()
                .map(|f| f.kitty_images.clone())
                .unwrap_or_default();
            state
                .vt
                .lock()
                .ok()
                .and_then(|mut vt| render_frame_with_kitty(&mut vt, &prev_images))
        };
        let Some(candidate) = candidate else {
            return true;
        };
        state.sync_mode_flags(&candidate);
        if let Ok(mut dst) = state.frame.lock() {
            let had_images = !dst.images.is_empty() && !dst.kitty_images.is_empty();
            let candidate_missing_images =
                candidate.images.is_empty() || candidate.kitty_images.is_empty();
            if had_images && candidate_missing_images {
                let blank_since = *self.kitty_blank_since.get_or_insert(now);
                if now.saturating_duration_since(blank_since) < KITTY_SWAP_GRACE_TIMEOUT {
                    return false;
                }
            }
            self.kitty_blank_since = None;
            *dst = Arc::new(candidate);
            state.frame_gen.fetch_add(1, Ordering::Relaxed);
        }
        state.notify_dirty();
        true
    }

    pub(crate) fn on_output(&mut self, state: &LiveTerminalState, force_immediate: bool) {
        let now = Instant::now();
        let (held, hold_gen, kitty_active, alt_screen) = Self::query_vt_state(state);

        if force_immediate {
            self.kitty_transfer_started = None;
            self.kitty_blank_since = None;
            state.rerender();
            self.last_render = Some(now);
            self.pending = false;
            self.hold_started = held.then_some(now);
            self.last_rendered_hold_gen = hold_gen;
            self.captured_frame_waiting = false;
            return;
        }

        // Check DEC Mode 2026 BEFORE `kitty_active`: programs like `terminal-browser` wrap every
        // frame in `\x1b[?2026h ... a=T,m=1..m=0 ... \x1b[?2026l` back-to-back at 60fps.
        // `on_render_hold` already snapshotted the previous completed frame (including its Kitty
        // BGRA pixels!) at `\x1b[?2026h`, so we can display it immediately at 60fps even while
        // the next frame's `m=1` chunks are actively streaming in!
        if held {
            self.kitty_transfer_started = None;
            let was_held = self.hold_started.is_some();
            let started = *self.hold_started.get_or_insert(now);
            let timed_out = now.saturating_duration_since(started) >= SYNC_OUTPUT_HOLD_TIMEOUT;
            if timed_out {
                if kitty_active {
                    // A huge multi-chunk Kitty frame is still arriving over a slow link: keep
                    // showing the previous complete frame instead of flashing mid-transfer.
                    self.hold_started = Some(now);
                    self.pending = true;
                    return;
                }
                if let Ok(mut vt) = state.vt.lock() {
                    vt.release_render_hold();
                }
                self.kitty_blank_since = None;
                state.rerender();
                self.last_render = Some(now);
                self.pending = false;
                self.hold_started = None;
                self.last_rendered_hold_gen = hold_gen;
                self.captured_frame_waiting = false;
                return;
            }

            // Detect a completed synchronized frame that ended and immediately started a new hold
            // within the same drained batch (captured in libghostty's render state).
            let completed_frame_captured = (was_held && hold_gen > self.last_rendered_hold_gen)
                || (!was_held && hold_gen >= self.last_rendered_hold_gen.saturating_add(2));

            if completed_frame_captured {
                self.hold_started = Some(now);
                self.captured_frame_waiting = true;
            } else if !was_held {
                // Freshly entered a single Mode 2026 hold: keep the already-drawn frame on screen.
                self.last_rendered_hold_gen = hold_gen;
            }

            if self.captured_frame_waiting
                && self
                    .last_render
                    .is_none_or(|t| now.saturating_duration_since(t) >= STREAM_FRAME_INTERVAL)
            {
                let committed = self.commit_render(state, now, alt_screen, true);
                if committed {
                    self.last_render = Some(now);
                    self.last_rendered_hold_gen = hold_gen;
                    self.captured_frame_waiting = false;
                }
            }
            // Keep pending = true so the 1s hold safety timeout remains armed.
            self.pending = true;
            return;
        }

        // Not inside Mode 2026: hold across un-synchronized multi-chunk Kitty transfers (`m=1`).
        if kitty_active {
            let started = *self.kitty_transfer_started.get_or_insert(now);
            if now.saturating_duration_since(started) < KITTY_TRANSFER_HOLD_TIMEOUT {
                self.pending = true;
                return;
            }
            self.kitty_transfer_started = Some(now);
        } else {
            self.kitty_transfer_started = None;
        }

        // Not held: release any previous hold tracking and pace at <= 60fps (0ms when idle).
        self.hold_started = None;
        self.captured_frame_waiting = false;
        self.last_rendered_hold_gen = hold_gen;
        let frame_ready = self
            .last_render
            .is_none_or(|t| now.saturating_duration_since(t) >= STREAM_FRAME_INTERVAL)
            || self.kitty_blank_since.is_some();
        if frame_ready {
            if self.commit_render(state, now, alt_screen, true) {
                self.last_render = Some(now);
                self.pending = false;
            } else {
                self.pending = true;
            }
        } else {
            self.pending = true;
        }
    }

    pub(crate) fn on_tick(&mut self, state: &LiveTerminalState) {
        if !self.pending {
            return;
        }
        self.on_output(state, false);
    }

    pub(crate) fn next_deadline(&self) -> Option<Instant> {
        if !self.pending {
            return None;
        }
        if let Some(started) = self.hold_started {
            if self.captured_frame_waiting {
                return Some(
                    self.last_render
                        .map(|t| t + STREAM_FRAME_INTERVAL)
                        .unwrap_or_else(Instant::now),
                );
            }
            return Some(started + SYNC_OUTPUT_HOLD_TIMEOUT);
        }
        if let Some(started) = self.kitty_transfer_started {
            return Some(started + KITTY_TRANSFER_HOLD_TIMEOUT);
        }
        if let Some(blank_since) = self.kitty_blank_since {
            return Some(blank_since + KITTY_SWAP_GRACE_TIMEOUT);
        }
        Some(
            self.last_render
                .map(|t| t + STREAM_FRAME_INTERVAL)
                .unwrap_or_else(Instant::now),
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StreamStatus {
    Connecting,
    Live,
    Reconnecting(String),
    Ended,
    Failed(String),
}

/// Shared terminal state updated by the background Rex data stream and read by the GPUI terminal view.
pub struct LiveTerminalState {
    pub vt: Mutex<VtTerminal>,
    pub frame: Mutex<Arc<RenderedFrame>>,
    /// Monotonic generation incremented whenever `frame` is replaced (enables O(1) shaped-line caching).
    pub frame_gen: AtomicU64,
    pub status: Mutex<StreamStatus>,
    pub dirty: watch::Sender<u64>,
    pub remote_cols: Mutex<u16>,
    pub remote_rows: Mutex<u16>,
    /// Most recent viewport size computed by the UI so initial attaches/reconnects use real dimensions.
    pub desired_size: Mutex<Option<(u16, u16)>>,
    /// Most recent physical device-pixel cell dimensions (`logical_cell * scale_factor`) for HiDPI Kitty Graphics.
    pub desired_cell_px: Mutex<(u32, u32)>,
    /// Incremented whenever a fresh snapshot is restored, a stream reconnects, or a remote resize arrives.
    pub stream_gen: AtomicU64,
    /// Lock-free cached terminal mode flags updated on every rendered frame / snapshot restore.
    pub alt_screen_cached: AtomicBool,
    pub mouse_tracking_cached: AtomicBool,
    /// Optional transient upload/paste progress or error banner shown inside the terminal view.
    pub upload_status: Mutex<Option<String>>,
    /// Active search query persisted across snapshot restores.
    pub search_query: Mutex<String>,
    /// Latest pending clipboard text emitted by the running TUI via OSC 52 / OSC 1337 / OSC 5522.
    pub pending_clipboard: Mutex<Option<String>>,
}

impl LiveTerminalState {
    pub fn new(cols: u16, rows: u16, fg: u32, bg: u32, cursor: u32) -> Arc<Self> {
        let mut vt = VtTerminal::new(cols, rows).expect("libghostty terminal");
        vt.set_default_colors(fg, bg, cursor);
        let frame = vt.render().unwrap_or_default();
        let alt_init = frame.is_alt_screen;
        let mouse_init = frame.mouse_tracking;
        let (dirty, _) = watch::channel(0u64);
        Arc::new(Self {
            vt: Mutex::new(vt),
            frame: Mutex::new(Arc::new(frame)),
            frame_gen: AtomicU64::new(1),
            status: Mutex::new(StreamStatus::Connecting),
            dirty,
            remote_cols: Mutex::new(cols),
            remote_rows: Mutex::new(rows),
            desired_size: Mutex::new(None),
            desired_cell_px: Mutex::new((8, 16)),
            stream_gen: AtomicU64::new(0),
            alt_screen_cached: AtomicBool::new(alt_init),
            mouse_tracking_cached: AtomicBool::new(mouse_init),
            upload_status: Mutex::new(None),
            search_query: Mutex::new(String::new()),
            pending_clipboard: Mutex::new(None),
        })
    }

    #[inline]
    pub fn sync_mode_flags(&self, frame: &RenderedFrame) {
        self.alt_screen_cached.store(frame.is_alt_screen, Ordering::Relaxed);
        self.mouse_tracking_cached.store(frame.mouse_tracking, Ordering::Relaxed);
    }

    pub fn stream_gen(&self) -> u64 {
        self.stream_gen.load(Ordering::Relaxed)
    }

    pub fn bump_stream_gen(&self) {
        self.stream_gen.fetch_add(1, Ordering::Relaxed);
    }

    pub fn push_clipboard_write(&self, text: String) {
        if !text.is_empty() {
            if let Ok(mut slot) = self.pending_clipboard.lock() {
                *slot = Some(text);
            }
            self.notify_dirty();
        }
    }

    pub fn take_clipboard_write(&self) -> Option<String> {
        self.pending_clipboard.lock().ok().and_then(|mut s| s.take())
    }

    pub fn set_desired_size(&self, cols: u16, rows: u16) {
        if let Ok(mut d) = self.desired_size.lock() {
            *d = Some((cols, rows));
        }
    }

    pub fn desired_size(&self) -> Option<(u16, u16)> {
        self.desired_size.lock().ok().and_then(|d| *d)
    }

    pub fn set_desired_cell_px(&self, cell_w: u32, cell_h: u32) {
        if cell_w > 0 && cell_h > 0 {
            if let Ok(mut d) = self.desired_cell_px.lock() {
                *d = (cell_w, cell_h);
            }
        }
    }

    pub fn desired_cell_px(&self) -> (u32, u32) {
        self.desired_cell_px
            .lock()
            .map(|d| *d)
            .unwrap_or((8, 16))
    }

    pub fn set_upload_status(&self, msg: Option<String>) {
        if let Ok(mut slot) = self.upload_status.lock() {
            *slot = msg;
        }
        self.notify_dirty();
    }

    pub fn upload_status(&self) -> Option<String> {
        self.upload_status.lock().ok().and_then(|s| s.clone())
    }

    pub fn notify_dirty(&self) {
        self.dirty.send_modify(|n| *n = n.wrapping_add(1));
    }

    pub fn frame_gen(&self) -> u64 {
        self.frame_gen.load(Ordering::Relaxed)
    }

    pub fn rerender(&self) {
        let prev_images = self
            .frame
            .lock()
            .map(|f| f.kitty_images.clone())
            .unwrap_or_default();
        if let Ok(mut vt) = self.vt.lock() {
            if let Some(frame) = render_frame_with_kitty(&mut vt, &prev_images) {
                self.sync_mode_flags(&frame);
                if let Ok(mut dst) = self.frame.lock() {
                    *dst = Arc::new(frame);
                    self.frame_gen.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
        self.notify_dirty();
    }

    pub fn set_status(&self, st: StreamStatus) {
        log::info!("Rex stream status -> {:?}", st);
        if let Ok(mut s) = self.status.lock() {
            *s = st;
        }
        self.notify_dirty();
    }

    pub fn scroll_delta(&self, lines: i32) {
        if let Ok(mut vt) = self.vt.lock() {
            vt.scroll_delta(lines);
        }
        self.rerender();
    }

    pub fn scroll_bottom(&self) {
        if let Ok(mut vt) = self.vt.lock() {
            vt.scroll_bottom();
        }
        self.rerender();
    }

    pub fn scroll_to_offset(&self, top_row: u32) {
        if let Ok(mut vt) = self.vt.lock() {
            vt.scroll_to_offset(top_row);
        }
        self.rerender();
    }

    pub fn hyperlink_at(&self, col: u16, row: u16) -> Option<(u16, u16, String)> {
        self.vt.lock().ok()?.hyperlink_at(col, row)
    }

    pub fn selection_begin(&self, col: u16, row: u16, granularity: u8) {
        if let Ok(mut vt) = self.vt.lock() {
            vt.selection_begin(col, row, granularity);
        }
        self.rerender();
    }

    pub fn selection_update(&self, col: u16, row: u16) {
        if let Ok(mut vt) = self.vt.lock() {
            vt.selection_update(col, row);
        }
        self.rerender();
    }

    pub fn selection_clear(&self) {
        if let Ok(mut vt) = self.vt.lock() {
            vt.selection_clear();
        }
        self.rerender();
    }

    pub fn selection_text(&self) -> Option<String> {
        self.vt.lock().ok()?.selection_text()
    }

    pub fn search_set(&self, query: &str) {
        if let Ok(mut slot) = self.search_query.lock() {
            *slot = query.to_string();
        }
        if let Ok(mut vt) = self.vt.lock() {
            vt.search_set(query);
        }
        self.rerender();
    }

    pub fn search_step(&self, next: bool) {
        if let Ok(mut vt) = self.vt.lock() {
            let _ = vt.search_step(next);
        }
        self.rerender();
    }

    /// Clear local `libghostty-vt` scrollback history (and optionally the active screen when `clear_screen` is true).
    /// No-op while an alternate-screen TUI app (vim, less, htop, etc.) is active.
    pub fn clear_local(&self, clear_screen: bool) {
        if let Ok(mut vt) = self.vt.lock() {
            vt.scroll_bottom();
            if !vt.is_alt_screen() {
                if clear_screen {
                    vt.write(b"\x1b[3J\x1b[2J\x1b[H");
                } else {
                    vt.write(b"\x1b[3J");
                }
            }
        }
        self.rerender();
    }

    pub fn encode_key(&self, ghostty_key: u32, mods: u16, consumed: u16, utf8: &str, unshifted: u32) -> Option<Vec<u8>> {
        self.vt.lock().ok()?.encode_key(ghostty_key, mods, consumed, utf8, unshifted)
    }

    pub fn is_alt_screen(&self) -> bool {
        self.alt_screen_cached.load(Ordering::Relaxed)
    }

    pub fn mouse_tracking(&self) -> bool {
        self.mouse_tracking_cached.load(Ordering::Relaxed)
    }

    pub fn bracketed_paste(&self) -> bool {
        self.vt.lock().map(|v| v.bracketed_paste()).unwrap_or(false)
    }

    pub fn pwd(&self) -> Option<String> {
        self.vt.lock().ok().and_then(|v| v.pwd())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn encode_mouse(
        &self,
        action: u8,
        button: u8,
        mods: u16,
        any_button_pressed: bool,
        x_px: f32,
        y_px: f32,
        screen_w_px: u32,
        screen_h_px: u32,
        cell_w_px: u32,
        cell_h_px: u32,
    ) -> Option<Vec<u8>> {
        self.vt.lock().ok()?.encode_mouse(
            action,
            button,
            mods,
            any_button_pressed,
            x_px,
            y_px,
            screen_w_px,
            screen_h_px,
            cell_w_px,
            cell_h_px,
        )
    }

    pub fn copy_kitty_bgra(&self, image_id: u32) -> Option<(u32, u32, Vec<u8>)> {
        self.vt.lock().ok()?.copy_kitty_bgra(image_id)
    }

    pub fn snapshot_frame(&self) -> Arc<RenderedFrame> {
        self.frame
            .lock()
            .map(|f| Arc::clone(&f))
            .unwrap_or_else(|_| Arc::new(RenderedFrame::default()))
    }

    pub fn status(&self) -> StreamStatus {
        self.status.lock().map(|s| s.clone()).unwrap_or(StreamStatus::Connecting)
    }
}

enum WsReadEvent {
    Binary(Bytes),
    Close(Option<CloseFrame>),
    Error(String),
    Eof,
}

fn resolve_theme_colors(
    slot: &Arc<std::sync::RwLock<crate::theme::TerminalThemeSpec>>,
) -> (u32, u32, u32) {
    slot.read()
        .map(|t| (t.fg, t.bg, t.cursor))
        .unwrap_or((0xE6E8EC, 0x17181B, 0x5B9BF8))
}

/// Runs a resumable Rex `/api/data` WebSocket stream for one terminal block, restoring its `GHOSTSNP`
/// snapshot into `libghostty-vt` and streaming live output until cancelled or ended.
///
/// WebSocket reading & ping/pong keepalive run on a dedicated lock-free I/O task decoupled from VT
/// parsing/rendering so high-bandwidth Kitty Graphics bursts (up to 1 GB/s from `terminal-browser`)
/// never backpressure the server's spool and trigger `1013: data reconnect required`.
pub async fn run_block_stream<F, Fut>(
    base_url: String,
    state: Arc<LiveTerminalState>,
    default_theme: Arc<std::sync::RwLock<crate::theme::TerminalThemeSpec>>,
    mut get_ticket: F,
    mut cancel_rx: watch::Receiver<bool>,
) where
    F: FnMut() -> Fut + Send + 'static,
    Fut: std::future::Future<Output = Result<String>> + Send,
{
    let mut resume_token: Option<[u8; 16]> = None;
    let mut received_bytes: u64 = 0;
    let mut parser: Option<TerminalStreamParser> = None;
    let mut snapshot_buf: Vec<u8> = Vec::new();
    let mut snapshot_applied = false;
    let mut attempts: u32 = 0;

    loop {
        if *cancel_rx.borrow() {
            return;
        }

        let is_fresh = resume_token.is_none();
        let handshake = if let Some(tok) = resume_token {
            state.set_status(StreamStatus::Reconnecting("resuming".into()));
            encode_resume(&tok, received_bytes)
        } else {
            state.set_status(if received_bytes > 0 {
                StreamStatus::Reconnecting("reconnecting".into())
            } else {
                StreamStatus::Connecting
            });
            match get_ticket().await {
                Ok(ticket) => match encode_hello(&ticket) {
                    Ok(h) => h,
                    Err(e) => {
                        state.set_status(StreamStatus::Failed(e.to_string()));
                        return;
                    }
                },
                Err(e) => {
                    let msg = e.to_string();
                    if msg.contains("not_found") || msg.contains("404") {
                        state.set_status(StreamStatus::Ended);
                        return;
                    }
                    state.set_status(StreamStatus::Reconnecting(msg));
                    let wait = Duration::from_millis((300u64 << attempts.min(5)).min(8000));
                    attempts += 1;
                    tokio::select! {
                        _ = sleep(wait) => continue,
                        _ = cancel_rx.changed() => return,
                    }
                }
            }
        };

        let ws = match connect_ws(&base_url, "/api/data", TERMINAL_SUBPROTOCOL).await {
            Ok(ws) => ws,
            Err(e) => {
                state.set_status(StreamStatus::Reconnecting(e.to_string()));
                let wait = Duration::from_millis((300u64 << attempts.min(5)).min(8000));
                attempts += 1;
                tokio::select! {
                    _ = sleep(wait) => continue,
                    _ = cancel_rx.changed() => return,
                }
            }
        };

        let (mut sink, mut stream) = ws.split();
        if sink.send(Message::Binary(handshake.into())).await.is_err() {
            continue;
        }

        // Dedicated lock-free WebSocket reader + Ping/Pong task so `stream.next()` never stalls
        // behind `state.vt.lock()`, `apply_snapshot()`, or GPUI texture uploads.
        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel::<WsReadEvent>();
        let (keepalive_tx, mut keepalive_rx) = watch::channel::<Option<Duration>>(None);
        let (reader_stop_tx, mut reader_stop_rx) = watch::channel(false);
        let mut reader_cancel = cancel_rx.clone();
        let reader_handle = tokio::spawn(async move {
            let mut keepalive_interval: Option<Duration> = None;
            let mut next_ping: Option<Instant> = None;
            let mut remote_closed = false;
            loop {
                let ping_dl = next_ping;
                tokio::select! {
                    biased;
                    _ = reader_cancel.changed() => break,
                    _ = reader_stop_rx.changed() => break,
                    res = keepalive_rx.changed() => {
                        if res.is_ok() {
                            keepalive_interval = *keepalive_rx.borrow();
                            next_ping = keepalive_interval.map(|d| Instant::now() + d);
                        }
                    }
                    item = stream.next() => {
                        match item {
                            Some(Ok(Message::Binary(data))) => {
                                if ev_tx.send(WsReadEvent::Binary(data)).is_err() {
                                    break;
                                }
                            }
                            Some(Ok(Message::Ping(d))) => {
                                let _ = sink.send(Message::Pong(d)).await;
                            }
                            Some(Ok(Message::Close(frame))) => {
                                remote_closed = true;
                                let _ = ev_tx.send(WsReadEvent::Close(frame));
                                break;
                            }
                            Some(Err(e)) => {
                                let _ = ev_tx.send(WsReadEvent::Error(e.to_string()));
                                break;
                            }
                            None => {
                                let _ = ev_tx.send(WsReadEvent::Eof);
                                break;
                            }
                            _ => {}
                        }
                    }
                    _ = async {
                        if let Some(dl) = ping_dl {
                            sleep_until(dl).await;
                        } else {
                            std::future::pending::<()>().await;
                        }
                    } => {
                        next_ping = keepalive_interval.map(|d| Instant::now() + d);
                        if let Err(e) = sink.send(Message::Ping(Vec::new().into())).await {
                            let _ = ev_tx.send(WsReadEvent::Error(format!("keepalive ping failed: {e}")));
                            break;
                        }
                    }
                }
            }
            if !remote_closed {
                let _ = tokio::time::timeout(Duration::from_millis(200), sink.close()).await;
            }
        });

        let mut welcomed = false;
        let mut ended_cleanly = false;
        let mut fatal = false;
        let mut pacer = RenderPacer::new();

        loop {
            let flush_deadline = pacer.next_deadline();
            tokio::select! {
                _ = cancel_rx.changed() => {
                    let _ = reader_stop_tx.send(true);
                    let _ = reader_handle.await;
                    return;
                }
                _ = async {
                    if let Some(dl) = flush_deadline {
                        sleep_until(dl).await;
                    } else {
                        std::future::pending::<()>().await;
                    }
                } => {
                    pacer.on_tick(&state);
                }
                item = ev_rx.recv() => {
                    let mut pending_item = item;
                    let mut drained_packets = 0usize;
                    let mut drained_bytes = 0usize;
                    let mut changed = false;
                    let mut force_flush = false;
                    let mut should_break = pending_item.is_none();
                    if should_break {
                        state.set_status(StreamStatus::Reconnecting("connection closed".into()));
                    }

                    // Batch consecutive binary chunks so we can lock `state.vt` ONCE across
                    // an entire Kitty Graphics burst (up to 16 MB) instead of thousands of micro-locks.
                    let mut output_batch: Vec<Bytes> = Vec::new();
                    let mut trailing_ctrl: Option<WsReadEvent> = None;

                    while let Some(ev) = pending_item.take() {
                        match ev {
                            WsReadEvent::Binary(data) => {
                                if !welcomed {
                                    match decode_reply(&data) {
                                        Some(DataReply::Welcome { token, keep_ms, nonce }) => {
                                            welcomed = true;
                                            resume_token = Some(token);
                                            let interval = Duration::from_millis(
                                                (keep_ms / 3).clamp(5_000, 20_000),
                                            );
                                            let _ = keepalive_tx.send(Some(interval));
                                            if is_fresh {
                                                received_bytes = 0;
                                                snapshot_buf.clear();
                                                snapshot_applied = false;
                                                parser = Some(TerminalStreamParser::new(nonce));
                                                pacer.reset();
                                            } else {
                                                attempts = 0;
                                            }
                                            state.set_status(StreamStatus::Live);
                                        }
                                        Some(DataReply::Reject { reason }) => {
                                            let detail = reject_reason_text(reason).to_string();
                                            if reason != 2 || attempts >= 1 {
                                                resume_token = None;
                                            }
                                            if matches!(reason, 5 | 6) {
                                                state.set_status(StreamStatus::Failed(detail));
                                                fatal = true;
                                            } else {
                                                state.set_status(StreamStatus::Reconnecting(detail));
                                            }
                                            should_break = true;
                                            break;
                                        }
                                        None => {}
                                    }
                                    // Immediately check if stream data followed WELCOME in the channel.
                                    if let Ok(next_ev) = ev_rx.try_recv() {
                                        pending_item = Some(next_ev);
                                    }
                                    continue;
                                }

                                received_bytes += data.len() as u64;
                                drained_packets += 1;
                                drained_bytes += data.len();
                                output_batch.push(data);

                                if drained_packets < STREAM_DRAIN_MAX_PACKETS
                                    && drained_bytes < STREAM_DRAIN_MAX_BYTES
                                {
                                    match ev_rx.try_recv() {
                                        Ok(next_ev) => pending_item = Some(next_ev),
                                        Err(mpsc::error::TryRecvError::Disconnected) => {
                                            state.set_status(StreamStatus::Reconnecting(
                                                "connection closed".into(),
                                            ));
                                            should_break = true;
                                        }
                                        Err(mpsc::error::TryRecvError::Empty) => {}
                                    }
                                }
                            }
                            other => {
                                trailing_ctrl = Some(other);
                                break;
                            }
                        }
                    }

                    // Process the drained binary batch with minimal `state.vt` lock acquisitions.
                    if !output_batch.is_empty() {
                        if let Some(p) = parser.as_mut() {
                            let mut vt_guard = state.vt.lock().ok();
                            for data in &output_batch {
                                let was_past = p.past_snapshot;
                                p.push(data, |chunk| match chunk {
                                    StreamChunk::Snapshot(bytes) => {
                                        snapshot_buf.extend_from_slice(bytes);
                                    }
                                    StreamChunk::Output(bytes) => {
                                        if !snapshot_applied && !snapshot_buf.is_empty() {
                                            drop(vt_guard.take());
                                            apply_snapshot(
                                                &state,
                                                &snapshot_buf,
                                                resolve_theme_colors(&default_theme),
                                            );
                                            snapshot_buf.clear();
                                            snapshot_applied = true;
                                            force_flush = true;
                                            vt_guard = state.vt.lock().ok();
                                        }
                                        if let Some(vt) = vt_guard.as_mut() {
                                            vt.write(bytes);
                                            if let Some(clip) = vt.take_clipboard_write() {
                                                state.push_clipboard_write(clip);
                                            }
                                        }
                                        changed = true;
                                    }
                                    StreamChunk::Message(msg) => {
                                        if !snapshot_applied && !snapshot_buf.is_empty() {
                                            drop(vt_guard.take());
                                            apply_snapshot(
                                                &state,
                                                &snapshot_buf,
                                                resolve_theme_colors(&default_theme),
                                            );
                                            snapshot_buf.clear();
                                            snapshot_applied = true;
                                        } else {
                                            drop(vt_guard.take());
                                        }
                                        handle_stream_message(&state, &msg);
                                        vt_guard = state.vt.lock().ok();
                                        changed = true;
                                        force_flush = true;
                                    }
                                });
                                if !was_past && p.past_snapshot {
                                    attempts = 0;
                                    if !snapshot_applied && !snapshot_buf.is_empty() {
                                        drop(vt_guard.take());
                                        apply_snapshot(
                                            &state,
                                            &snapshot_buf,
                                            resolve_theme_colors(&default_theme),
                                        );
                                        snapshot_buf.clear();
                                        snapshot_applied = true;
                                        vt_guard = state.vt.lock().ok();
                                    }
                                    state.bump_stream_gen();
                                    changed = true;
                                    force_flush = true;
                                }
                            }
                        }
                    }

                    if let Some(ctrl) = trailing_ctrl {
                        match ctrl {
                            WsReadEvent::Close(frame) => {
                                let code = frame.as_ref().map(|f| u16::from(f.code)).unwrap_or(1006);
                                if code == 1000 || code == 4000 {
                                    if changed {
                                        pacer.on_output(&state, true);
                                        changed = false;
                                    }
                                    state.set_status(StreamStatus::Ended);
                                    ended_cleanly = true;
                                } else {
                                    if code == 1008 || code == 1013 {
                                        resume_token = None;
                                    }
                                    let reason = frame
                                        .as_ref()
                                        .map(|f| f.reason.to_string())
                                        .filter(|s| !s.is_empty())
                                        .unwrap_or_else(|| format!("ws close {code}"));
                                    state.set_status(StreamStatus::Reconnecting(reason));
                                }
                                should_break = true;
                            }
                            WsReadEvent::Error(msg) => {
                                log::warn!("rex data stream error on {base_url}: {msg}");
                                state.set_status(StreamStatus::Reconnecting(msg));
                                should_break = true;
                            }
                            WsReadEvent::Eof => {
                                state.set_status(StreamStatus::Reconnecting("connection closed".into()));
                                should_break = true;
                            }
                            WsReadEvent::Binary(_) => {}
                        }
                    }

                    if changed {
                        pacer.on_output(&state, force_flush);
                    }
                    if should_break {
                        break;
                    }
                }
            }
        }

        let _ = reader_stop_tx.send(true);
        let _ = reader_handle.await;

        if ended_cleanly || fatal || *cancel_rx.borrow() {
            return;
        }
        if attempts >= 2 {
            resume_token = None;
        }
        let wait = Duration::from_millis((250u64 << attempts.min(5)).min(8000));
        attempts += 1;
        tokio::select! {
            _ = sleep(wait) => {}
            _ = cancel_rx.changed() => return,
        }
    }
}

fn render_frame_with_kitty(
    vt: &mut VtTerminal,
    prev_images: &HashMap<(u32, u64), Arc<crate::vt::KittyBgraImage>>,
) -> Option<RenderedFrame> {
    let mut frame = vt.render()?;
    if !frame.images.is_empty() {
        let mut map = HashMap::with_capacity(frame.images.len());
        for p in &frame.images {
            let key = (p.image_id, p.generation);
            if map.contains_key(&key) {
                continue;
            }
            if let Some(existing) = prev_images.get(&key) {
                map.insert(key, existing.clone());
            } else if let Some(img) = vt.copy_kitty_bgra_for_gen(p.image_id, p.generation) {
                map.insert(key, Arc::new(img));
            }
        }
        frame.kitty_images = map;
    }
    Some(frame)
}

fn apply_snapshot(state: &LiveTerminalState, bytes: &[u8], default_colors: (u32, u32, u32)) {
    if let Some(mut restored) = VtTerminal::from_snapshot(bytes) {
        restored.set_default_colors(default_colors.0, default_colors.1, default_colors.2);
        let (cols, rows) = restored.size();
        if cols > 0 && rows > 0 {
            let (snap_cw, snap_ch) = restored.cell_pixel_size();
            if snap_cw == 0 || snap_ch == 0 {
                let (cw, ch) = state.desired_cell_px();
                restored.resize(cols, rows, cw, ch);
            }
            if let Ok(mut rc) = state.remote_cols.lock() {
                *rc = cols;
            }
            if let Ok(mut rr) = state.remote_rows.lock() {
                *rr = rows;
            }
        }
        let active_query = state
            .search_query
            .lock()
            .map(|q| q.clone())
            .unwrap_or_default();
        if !active_query.is_empty() {
            restored.search_set(&active_query);
        }
        state
            .alt_screen_cached
            .store(restored.is_alt_screen(), Ordering::Relaxed);
        state
            .mouse_tracking_cached
            .store(restored.mouse_tracking(), Ordering::Relaxed);
        if let Ok(mut vt) = state.vt.lock() {
            *vt = restored;
        }
        state.bump_stream_gen();
    }
}

pub(crate) fn handle_stream_message(state: &LiveTerminalState, msg: &Value) {
    if msg.get("type").and_then(|t| t.as_str()) == Some("resize") {
        // Rex sends `"cols"` in `/api/data` APC resize messages (while RPC uses `"columns"`).
        let cols = msg
            .get("cols")
            .or_else(|| msg.get("columns"))
            .and_then(|v| v.as_u64())
            .unwrap_or(0) as u16;
        let rows = msg.get("rows").and_then(|v| v.as_u64()).unwrap_or(0) as u16;
        let (fallback_cw, fallback_ch) = state.desired_cell_px();
        let cw = msg
            .get("cell_width_px")
            .or_else(|| msg.get("cell_w"))
            .and_then(|v| v.as_u64())
            .map(|v| v as u32)
            .filter(|&v| v > 0)
            .unwrap_or(fallback_cw);
        let ch = msg
            .get("cell_height_px")
            .or_else(|| msg.get("cell_h"))
            .and_then(|v| v.as_u64())
            .map(|v| v as u32)
            .filter(|&v| v > 0)
            .unwrap_or(fallback_ch);
        if cols > 0 && rows > 0 {
            if let Ok(mut rc) = state.remote_cols.lock() {
                *rc = cols;
            }
            if let Ok(mut rr) = state.remote_rows.lock() {
                *rr = rows;
            }
            if let Ok(mut vt) = state.vt.lock() {
                vt.resize(cols, rows, cw.max(1), ch.max(1));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn handle_stream_message_accepts_rex_cols_and_columns_resize() {
        let state = LiveTerminalState::new(80, 24, 0xE6E8EC, 0x17181B, 0x5B9BF8);

        // Real Rex `/api/data` APC resize messages use `"cols"`, not `"columns"`.
        handle_stream_message(&state, &json!({ "type": "resize", "cols": 132, "rows": 42 }));
        state.rerender();
        let frame = state.snapshot_frame();
        assert_eq!((frame.cols, frame.rows), (132, 42));
        assert_eq!(*state.remote_cols.lock().unwrap(), 132);
        assert_eq!(*state.remote_rows.lock().unwrap(), 42);

        // Also keep compatibility with `"columns"`.
        handle_stream_message(
            &state,
            &json!({ "type": "resize", "columns": 96, "rows": 30, "cell_width_px": 9, "cell_height_px": 18 }),
        );
        state.rerender();
        let frame = state.snapshot_frame();
        assert_eq!((frame.cols, frame.rows), (96, 30));
    }

    #[test]
    fn render_pacer_coalesces_bursts_and_honors_mode_2026_hold() {
        let state = LiveTerminalState::new(40, 6, 0xE6E8EC, 0x17181B, 0x5B9BF8);
        let mut pacer = RenderPacer::new();

        // Idle output renders immediately (0ms latency)
        state.vt.lock().unwrap().write(b"FIRST");
        pacer.on_output(&state, false);
        assert!(state.snapshot_frame().plain_text().contains("FIRST"));
        assert!(pacer.next_deadline().is_none());

        // Immediate burst within 16ms is deferred until the next frame tick
        state.vt.lock().unwrap().write(b" SECOND");
        pacer.on_output(&state, false);
        assert!(pacer.next_deadline().is_some());
        assert!(!state.snapshot_frame().plain_text().contains("SECOND"));

        // Mode 2026 synchronized redraw holds rendering until mode 2026 exits
        state
            .vt
            .lock()
            .unwrap()
            .write(b"\x1b[?2026h\x1b[2J\x1b[HINTERMEDIATE_SCROLL");
        pacer.on_output(&state, false);
        assert!(pacer.next_deadline().is_some());
        assert!(!state.snapshot_frame().plain_text().contains("INTERMEDIATE_SCROLL"));

        // Once mode 2026 closes, flushing shows the final screen directly
        state.vt.lock().unwrap().write(b"\x1b[2J\x1b[HFINAL_SCREEN\x1b[?2026l");
        pacer.on_output(&state, true);
        let text = state.snapshot_frame().plain_text();
        assert!(text.contains("FINAL_SCREEN"));
        assert!(!text.contains("INTERMEDIATE_SCROLL"));
    }

    #[test]
    fn render_pacer_holds_kitty_chunked_transfers_and_alt_screen_swaps() {
        let state = LiveTerminalState::new(40, 12, 0xE6E8EC, 0x17181B, 0x5B9BF8);
        let mut pacer = RenderPacer::new();

        // Enter alt screen and display Kitty image #1 (1x1 red RGBA pixel: /wAA/w==)
        state
            .vt
            .lock()
            .unwrap()
            .write(b"\x1b[?1049h\x1b_Ga=T,f=32,s=1,v=1,i=1,q=2;/wAA/w==\x1b\\");
        pacer.on_output(&state, true);
        let f1 = state.snapshot_frame();
        assert_eq!(f1.images.len(), 1);
        assert_eq!(f1.images[0].image_id, 1);

        // Simulate `terminal-browser` deleting old image #1 in one packet before sending #2
        // (past the 16ms pacing window so `commit_render` actively evaluates the blank frame):
        // alt-screen swap grace must keep image #1 displayed instead of flashing blank!
        pacer.last_render = None;
        state.vt.lock().unwrap().write(b"\x1b_Ga=d,d=I,i=1,q=2\x1b\\");
        pacer.on_output(&state, false);
        let during_gap = state.snapshot_frame();
        assert_eq!(during_gap.images.len(), 1);
        assert_eq!(during_gap.images[0].image_id, 1);
        assert!(pacer.kitty_blank_since.is_some());
        assert!(pacer.next_deadline().is_some());

        // First chunk (m=1) of replacement image #2: pacer holds during active Kitty transfer
        state
            .vt
            .lock()
            .unwrap()
            .write(b"\x1b_Ga=T,f=32,s=1,v=1,i=2,q=2,m=1;/wAA\x1b\\");
        pacer.on_output(&state, false);
        let mid_transfer = state.snapshot_frame();
        assert_eq!(mid_transfer.images.len(), 1);
        assert_eq!(mid_transfer.images[0].image_id, 1);
        assert!(pacer.kitty_transfer_started.is_some());
        assert!(pacer.next_deadline().is_some());

        // Final chunk (m=0) completes image #2 -> swaps directly from #1 to #2 with zero blank frame
        state.vt.lock().unwrap().write(b"\x1b_Gm=0;/w==\x1b\\");
        pacer.on_output(&state, false);
        let f2 = state.snapshot_frame();
        assert_eq!(f2.images.len(), 1);
        assert_eq!(f2.images[0].image_id, 2);
        assert!(pacer.kitty_blank_since.is_none());
        assert!(pacer.kitty_transfer_started.is_none());

        // Exiting alt screen clears the Kitty image immediately without waiting for grace
        state.vt.lock().unwrap().write(b"\x1b[?1049l");
        pacer.last_render = None;
        pacer.on_output(&state, false);
        assert!(state.snapshot_frame().images.is_empty());
    }

    /// Manual live stress test against local Rex + `terminal-browser` verifying zero `1013` drops.
    #[test]
    #[ignore]
    fn live_terminal_browser_stream_no_1013_reconnect() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let out = std::process::Command::new("rex")
                .args(["new", "--json", "retty-kitty-stress"])
                .output()
                .expect("rex new");
            assert!(out.status.success());
            let v: Value = serde_json::from_slice(&out.stdout).unwrap();
            let sid = v["session_id"].as_str().unwrap().to_string();

            let res = async {
                let (client, _ev, _closed) =
                    crate::rex::control::ControlClient::connect("local://", None)
                        .await
                        .expect("control connect");
                let att = client
                    .call("session.attach", Some(json!({ "session_id": sid })))
                    .await
                    .expect("attach");
                let att_s = att.to_string();
                let start = att_s.find("block:").expect("block_id");
                let bid: String = att_s[start..]
                    .chars()
                    .take_while(|c| c.is_ascii_alphanumeric() || *c == ':' || *c == '-')
                    .collect();
                let _ = client
                    .call(
                        "session.own_block",
                        Some(json!({ "session_id": sid, "block_ids": [bid], "mode": "take" })),
                    )
                    .await;
                let _ = client
                    .call(
                        "com.superlogical.terminal.resize",
                        Some(json!({
                            "session_id": sid,
                            "block_id": bid,
                            "args": { "columns": 120, "rows": 40, "cell_width_px": 16, "cell_height_px": 38 }
                        })),
                    )
                    .await;

                let state = LiveTerminalState::new(120, 40, 0xE6E8EC, 0x17181B, 0x5B9BF8);
                let (cancel_tx, cancel_rx) = watch::channel(false);
                let c_ticket = client.clone();
                let sid_t = sid.clone();
                let bid_t = bid.clone();
                let st_task = state.clone();
                let handle = tokio::spawn(run_block_stream(
                    "local://".into(),
                    st_task,
                    Arc::new(std::sync::RwLock::new(
                        crate::theme::Theme::REX_DARK.terminal_spec(),
                    )),
                    move || {
                        let c = c_ticket.clone();
                        let s = sid_t.clone();
                        let b = bid_t.clone();
                        async move {
                            let r = c
                                .call(
                                    "data.connect",
                                    Some(json!({
                                        "session_id": s,
                                        "block_id": b,
                                        "data_ref_id": "terminal",
                                        "subprotocol": TERMINAL_SUBPROTOCOL,
                                    })),
                                )
                                .await?;
                            Ok(r["ticket"].as_str().unwrap().to_string())
                        }
                    },
                    cancel_rx,
                ));

                sleep(Duration::from_millis(1200)).await;
                assert_eq!(state.status(), StreamStatus::Live);
                let _ = client
                    .call(
                        "com.superlogical.terminal.write",
                        Some(json!({
                            "session_id": sid,
                            "block_id": bid,
                            "args": { "data": "$HOME/.local/bin/terminal-browser open https://www.sina.com.cn\r" }
                        })),
                    )
                    .await;

                let mut saw_images = 0usize;
                let mut unique_gens = 0usize;
                let mut blank_gaps = 0usize;
                let mut missing_pixels = 0usize;
                let mut reconnects = Vec::new();
                let mut last_key = (0u32, 0u64);
                let mut scrolled = false;
                let t0 = Instant::now();
                while t0.elapsed() < Duration::from_secs(7) {
                    if !scrolled && t0.elapsed() > Duration::from_secs(3) {
                        scrolled = true;
                        for _ in 0..8 {
                            let _ = client
                                .call(
                                    "com.superlogical.terminal.write",
                                    Some(json!({
                                        "session_id": sid,
                                        "block_id": bid,
                                        "args": { "data": "\x1b[<65;60;20M" }
                                    })),
                                )
                                .await;
                            sleep(Duration::from_millis(40)).await;
                        }
                    }
                    let st = state.status();
                    if st != StreamStatus::Live {
                        reconnects.push((t0.elapsed().as_millis(), format!("{st:?}")));
                    }
                    let f = state.snapshot_frame();
                    if let Some(first) = f.images.first() {
                        saw_images += 1;
                        let key = (first.image_id, first.generation);
                        if let Some(snap) = f.kitty_images.get(&key) {
                            assert_eq!(snap.bgra.len(), (snap.width * snap.height * 4) as usize);
                            if key != last_key {
                                unique_gens += 1;
                                last_key = key;
                            }
                        } else {
                            missing_pixels += 1;
                        }
                    } else if saw_images > 0 {
                        blank_gaps += 1;
                    }
                    sleep(Duration::from_millis(16)).await;
                }
                let _ = cancel_tx.send(true);
                let _ = handle.await;
                eprintln!(
                    "STRESS_RESULT saw_images={saw_images} unique_gens={unique_gens} blank_gaps={blank_gaps} missing_pixels={missing_pixels} reconnects={reconnects:?}"
                );
                assert!(saw_images > 0, "expected Kitty images from terminal-browser");
                assert!(unique_gens >= 3, "expected animated frame updates, got {unique_gens}");
                assert_eq!(blank_gaps, 0, "must never flash blank between animated Kitty frames");
                assert_eq!(missing_pixels, 0, "every Kitty placement must carry pre-snapshotted BGRA pixels");
                assert!(
                    reconnects.is_empty(),
                    "unexpected reconnects during terminal-browser burst: {reconnects:?}"
                );
            }
            .await;
            let _ = std::process::Command::new("rex")
                .args(["kill", &sid])
                .status();
            res
        });
    }

    #[test]
    fn apply_snapshot_uses_latest_default_theme_colors() {
        let light = crate::theme::Theme::REX_LIGHT.terminal_spec();
        let dark = crate::theme::Theme::REX_DARK.terminal_spec();
        let theme_slot = Arc::new(std::sync::RwLock::new(light));

        // Initial terminal created while system was in Light mode.
        let (fg0, bg0, cur0) = resolve_theme_colors(&theme_slot);
        assert_eq!(bg0, light.bg);
        let state = LiveTerminalState::new(80, 24, fg0, bg0, cur0);
        assert_eq!(state.snapshot_frame().default_bg, light.bg);

        // System switches to Dark mode while connected, then a network switch reconnects.
        *theme_slot.write().unwrap() = dark;
        let (fg1, bg1, cur1) = resolve_theme_colors(&theme_slot);
        assert_eq!((fg1, bg1, cur1), (dark.fg, dark.bg, dark.cursor));

        if let Ok(mut vt) = state.vt.lock() {
            vt.set_default_colors(fg1, bg1, cur1);
        }
        state.rerender();
        assert_eq!(state.snapshot_frame().default_bg, dark.bg);
        assert_eq!(state.snapshot_frame().default_fg, dark.fg);
    }
}
