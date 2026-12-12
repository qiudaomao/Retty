use crate::rex::protocol::TERMINAL_SUBPROTOCOL;
use crate::rex::stream::{decode_reply, encode_hello, encode_resume, reject_reason_text, DataReply, StreamChunk, TerminalStreamParser};
use crate::rex::transport::connect_ws;
use crate::vt::{RenderedFrame, VtTerminal};
use anyhow::Result;
use futures_util::{SinkExt, StreamExt};
use serde_json::Value;
use std::sync::{Arc, Mutex};
use tokio::sync::watch;
use tokio::time::{sleep, Duration};
use tokio_tungstenite::tungstenite::Message;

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
        })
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

    pub fn encode_key(&self, ghostty_key: u32, mods: u16, consumed: u16, utf8: &str, unshifted: u32) -> Option<Vec<u8>> {
        self.vt.lock().ok()?.encode_key(ghostty_key, mods, consumed, utf8, unshifted)
    }

    pub fn is_alt_screen(&self) -> bool {
        self.vt.lock().map(|v| v.is_alt_screen()).unwrap_or(false)
    }

    pub fn mouse_tracking(&self) -> bool {
        self.vt.lock().map(|v| v.mouse_tracking()).unwrap_or(false)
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

        loop {
            tokio::select! {
                _ = cancel_rx.changed() => {
                    let _ = sink.close().await;
                    return;
                }
                item = stream.next() => {
                    match item {
                        Some(Ok(Message::Binary(data))) => {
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
                                        break;
                                    }
                                    None => {}
                                }
                                continue;
                            }

                            received_bytes += data.len() as u64;
                            let mut changed = false;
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
                                            changed = true;
                                        }
                                        handle_stream_message(&state, &msg);
                                        changed = true;
                                    }
                                });
                                if !was_past && p.past_snapshot {
                                    attempts = 0;
                                    if !snapshot_applied && !snapshot_buf.is_empty() {
                                        apply_snapshot(&state, &snapshot_buf, default_colors);
                                        snapshot_buf.clear();
                                        snapshot_applied = true;
                                    }
                                    changed = true;
                                }
                            }
                            if changed {
                                state.rerender();
                            }
                        }
                        Some(Ok(Message::Ping(d))) => {
                            let _ = sink.send(Message::Pong(d)).await;
                        }
                        Some(Ok(Message::Close(frame))) => {
                            let code = frame.as_ref().map(|f| u16::from(f.code)).unwrap_or(1006);
                            if code == 1000 || code == 4000 {
                                state.set_status(StreamStatus::Ended);
                                ended_cleanly = true;
                            } else if code == 1008 || code == 1013 {
                                resume_token = None;
                            }
                            break;
                        }
                        Some(Err(_)) | None => break,
                        _ => {}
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
        if let Ok(mut vt) = state.vt.lock() {
            *vt = restored;
        }
    }
}

fn handle_stream_message(state: &LiveTerminalState, msg: &Value) {
    if msg.get("type").and_then(|t| t.as_str()) == Some("resize") {
        let cols = msg.get("columns").and_then(|v| v.as_u64()).unwrap_or(0) as u16;
        let rows = msg.get("rows").and_then(|v| v.as_u64()).unwrap_or(0) as u16;
        let cw = msg.get("cell_width_px").and_then(|v| v.as_u64()).unwrap_or(8) as u32;
        let ch = msg.get("cell_height_px").and_then(|v| v.as_u64()).unwrap_or(16) as u32;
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
