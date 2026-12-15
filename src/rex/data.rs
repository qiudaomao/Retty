use crate::rex::protocol::TERMINAL_SUBPROTOCOL;
use crate::rex::stream::{decode_reply, encode_hello, encode_resume, reject_reason_text, DataReply, StreamChunk, TerminalStreamParser};
use crate::rex::transport::connect_ws;
use crate::vt::{RenderedFrame, VtTerminal};
use anyhow::Result;
use futures_util::{FutureExt, SinkExt, StreamExt};
use serde_json::Value;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::watch;
use tokio::time::{sleep, sleep_until, Duration, Instant};
use tokio_tungstenite::tungstenite::Message;

/// Target frame pacing interval (~60 fps) when coalescing high-throughput terminal bursts.
/// Idle output still renders with 0 ms latency.
pub(crate) const STREAM_FRAME_INTERVAL: Duration = Duration::from_millis(16);
/// Safety timeout (matching Ghostty/Kitty) in case a program forgets to clear DEC Mode 2026.
pub(crate) const SYNC_OUTPUT_HOLD_TIMEOUT: Duration = Duration::from_millis(1000);
/// Upper bound on immediately queued packets drained before checking timers/control messages.
pub(crate) const STREAM_DRAIN_MAX_PACKETS: usize = 64;
pub(crate) const STREAM_DRAIN_MAX_BYTES: usize = 512 * 1024;

/// Coalesces rapid VT output bursts to display refresh cadence while respecting
/// DEC Mode 2026 (Synchronized Output) render holds with a 1s safety timeout.
#[derive(Default)]
pub(crate) struct RenderPacer {
    last_render: Option<Instant>,
    pending: bool,
    hold_started: Option<Instant>,
    last_rendered_hold_gen: u64,
    captured_frame_waiting: bool,
}

impl RenderPacer {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn reset(&mut self) {
        *self = Self::default();
    }

    fn query_hold(state: &LiveTerminalState) -> (bool, u64) {
        state
            .vt
            .lock()
            .map(|vt| (vt.is_render_held(), vt.render_hold_gen()))
            .unwrap_or((false, 0))
    }

    pub(crate) fn on_output(&mut self, state: &LiveTerminalState, force_immediate: bool) {
        let now = Instant::now();
        let (held, hold_gen) = Self::query_hold(state);

        if force_immediate {
            state.rerender();
            self.last_render = Some(now);
            self.pending = false;
            self.hold_started = held.then_some(now);
            self.last_rendered_hold_gen = hold_gen;
            self.captured_frame_waiting = false;
            return;
        }

        if held {
            let was_held = self.hold_started.is_some();
            let started = *self.hold_started.get_or_insert(now);
            let timed_out = now.saturating_duration_since(started) >= SYNC_OUTPUT_HOLD_TIMEOUT;
            if timed_out {
                if let Ok(mut vt) = state.vt.lock() {
                    vt.release_render_hold();
                }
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
                state.rerender();
                self.last_render = Some(now);
                self.last_rendered_hold_gen = hold_gen;
                self.captured_frame_waiting = false;
            }
            // Keep pending = true so the 1s hold safety timeout remains armed.
            self.pending = true;
            return;
        }

        // Not held: release any previous hold tracking and pace at <= 60fps (0ms when idle).
        self.hold_started = None;
        self.captured_frame_waiting = false;
        self.last_rendered_hold_gen = hold_gen;
        if self
            .last_render
            .is_none_or(|t| now.saturating_duration_since(t) >= STREAM_FRAME_INTERVAL)
        {
            state.rerender();
            self.last_render = Some(now);
            self.pending = false;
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
    pub frame: Mutex<RenderedFrame>,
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
    /// Optional transient upload/paste progress or error banner shown inside the terminal view.
    pub upload_status: Mutex<Option<String>>,
    /// Active search query persisted across snapshot restores.
    pub search_query: Mutex<String>,
}

impl LiveTerminalState {
    pub fn new(cols: u16, rows: u16, fg: u32, bg: u32, cursor: u32) -> Arc<Self> {
        let mut vt = VtTerminal::new(cols, rows).expect("libghostty terminal");
        vt.set_default_colors(fg, bg, cursor);
        let frame = vt.render().unwrap_or_default();
        let (dirty, _) = watch::channel(0u64);
        Arc::new(Self {
            vt: Mutex::new(vt),
            frame: Mutex::new(frame),
            status: Mutex::new(StreamStatus::Connecting),
            dirty,
            remote_cols: Mutex::new(cols),
            remote_rows: Mutex::new(rows),
            desired_size: Mutex::new(None),
            desired_cell_px: Mutex::new((8, 16)),
            stream_gen: AtomicU64::new(0),
            upload_status: Mutex::new(None),
            search_query: Mutex::new(String::new()),
        })
    }

    pub fn stream_gen(&self) -> u64 {
        self.stream_gen.load(Ordering::Relaxed)
    }

    pub fn bump_stream_gen(&self) {
        self.stream_gen.fetch_add(1, Ordering::Relaxed);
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

    pub fn rerender(&self) {
        if let Ok(mut vt) = self.vt.lock() {
            if let Some(frame) = vt.render() {
                if let Ok(mut dst) = self.frame.lock() {
                    *dst = frame;
                }
            }
        }
        self.notify_dirty();
    }

    pub fn set_status(&self, st: StreamStatus) {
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
        self.vt.lock().map(|v| v.is_alt_screen()).unwrap_or(false)
    }

    pub fn mouse_tracking(&self) -> bool {
        self.vt.lock().map(|v| v.mouse_tracking()).unwrap_or(false)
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

    pub fn copy_kitty_rgba(&self, image_id: u32) -> Option<(u32, u32, Vec<u8>)> {
        self.vt.lock().ok()?.copy_kitty_rgba(image_id)
    }

    pub fn snapshot_frame(&self) -> RenderedFrame {
        self.frame.lock().map(|f| f.clone()).unwrap_or_default()
    }

    pub fn status(&self) -> StreamStatus {
        self.status.lock().map(|s| s.clone()).unwrap_or(StreamStatus::Connecting)
    }
}

/// Runs a resumable Rex `/api/data` WebSocket stream for one terminal block, restoring its `GHOSTSNP`
/// snapshot into `libghostty-vt` and streaming live output until cancelled or ended.
pub async fn run_block_stream<F, Fut>(
    base_url: String,
    state: Arc<LiveTerminalState>,
    default_colors: (u32, u32, u32),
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

        let mut welcomed = false;
        let mut ended_cleanly = false;
        let mut fatal = false;
        let mut pacer = RenderPacer::new();

        loop {
            let flush_deadline = pacer.next_deadline();
            tokio::select! {
                _ = cancel_rx.changed() => {
                    let _ = sink.close().await;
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
                item = stream.next() => {
                    let mut pending_item = item;
                    let mut drained_packets = 0usize;
                    let mut drained_bytes = 0usize;
                    let mut changed = false;
                    let mut force_flush = false;
                    let mut should_break = pending_item.is_none();

                    while let Some(ev) = pending_item.take() {
                        match ev {
                            Ok(Message::Binary(data)) => {
                                if !welcomed {
                                    match decode_reply(&data) {
                                        Some(DataReply::Welcome { token, nonce, .. }) => {
                                            welcomed = true;
                                            resume_token = Some(token);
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
                                            if reason != 2 {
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
                                    continue;
                                }

                                received_bytes += data.len() as u64;
                                drained_packets += 1;
                                drained_bytes += data.len();
                                if let Some(p) = parser.as_mut() {
                                    let was_past = p.past_snapshot;
                                    p.push(&data, |chunk| match chunk {
                                        StreamChunk::Snapshot(bytes) => {
                                            snapshot_buf.extend_from_slice(bytes);
                                        }
                                        StreamChunk::Output(bytes) => {
                                            if !snapshot_applied && !snapshot_buf.is_empty() {
                                                apply_snapshot(&state, &snapshot_buf, default_colors);
                                                snapshot_buf.clear();
                                                snapshot_applied = true;
                                                force_flush = true;
                                            }
                                            if let Ok(mut vt) = state.vt.lock() {
                                                vt.write(bytes);
                                            }
                                            changed = true;
                                        }
                                        StreamChunk::Message(msg) => {
                                            if !snapshot_applied && !snapshot_buf.is_empty() {
                                                apply_snapshot(&state, &snapshot_buf, default_colors);
                                                snapshot_buf.clear();
                                                snapshot_applied = true;
                                            }
                                            handle_stream_message(&state, &msg);
                                            changed = true;
                                            force_flush = true;
                                        }
                                    });
                                    if !was_past && p.past_snapshot {
                                        attempts = 0;
                                        if !snapshot_applied && !snapshot_buf.is_empty() {
                                            apply_snapshot(&state, &snapshot_buf, default_colors);
                                            snapshot_buf.clear();
                                            snapshot_applied = true;
                                        }
                                        state.bump_stream_gen();
                                        changed = true;
                                        force_flush = true;
                                    }
                                }

                                // Non-blockingly drain any additional queued binary frames so large bursts
                                // (such as long history redraws on resize) feed libghostty-vt without
                                // stalling the socket reader on per-packet renders.
                                if welcomed
                                    && !force_flush
                                    && drained_packets < STREAM_DRAIN_MAX_PACKETS
                                    && drained_bytes < STREAM_DRAIN_MAX_BYTES
                                {
                                    if let Some(next_ev) = stream.next().now_or_never() {
                                        pending_item = next_ev;
                                        if pending_item.is_none() {
                                            should_break = true;
                                        }
                                    }
                                }
                            }
                            Ok(Message::Ping(d)) => {
                                let _ = sink.send(Message::Pong(d)).await;
                            }
                            Ok(Message::Close(frame)) => {
                                let code = frame.as_ref().map(|f| u16::from(f.code)).unwrap_or(1006);
                                if code == 1000 || code == 4000 {
                                    if changed {
                                        pacer.on_output(&state, true);
                                        changed = false;
                                    }
                                    state.set_status(StreamStatus::Ended);
                                    ended_cleanly = true;
                                } else if code == 1008 || code == 1013 {
                                    resume_token = None;
                                }
                                should_break = true;
                                break;
                            }
                            Err(_) => {
                                should_break = true;
                                break;
                            }
                            _ => {}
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

        if ended_cleanly || fatal || *cancel_rx.borrow() {
            return;
        }
        let wait = Duration::from_millis((250u64 << attempts.min(5)).min(8000));
        attempts += 1;
        tokio::select! {
            _ = sleep(wait) => {}
            _ = cancel_rx.changed() => return,
        }
    }
}

fn apply_snapshot(state: &LiveTerminalState, bytes: &[u8], default_colors: (u32, u32, u32)) {
    if let Some(mut restored) = VtTerminal::from_snapshot(bytes) {
        restored.set_default_colors(default_colors.0, default_colors.1, default_colors.2);
        let (cols, rows) = restored.size();
        if cols > 0 && rows > 0 {
            let (cw, ch) = state.desired_cell_px();
            restored.resize(cols, rows, cw, ch);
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
}
