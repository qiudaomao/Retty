use crate::herdr::protocol::{
    ChannelPacket, Frame, HcAttachResult, HcEventMsg, HcFileReadResult, HcHelloResult,
    HcMachineListResult, HcMachineView, HcSubscribeResult, HcTerminal, FRAME_CLOSE, FRAME_DATA,
    FRAME_HEADER_LEN, FRAME_RESIZE,
};
use anyhow::{anyhow, Context, Result};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::PathBuf;
use std::pin::Pin;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex, OnceLock};
use std::task::{Context as TaskContext, Poll};
use tokio::io::{
    AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader, ReadBuf,
};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::{mpsc, oneshot, Mutex};

trait HerdrIo: AsyncRead + AsyncWrite + Send + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin> HerdrIo for T {}
type BoxedHerdrIo = Pin<Box<dyn HerdrIo>>;

struct ChildStdioIo {
    _tracked: crate::ssh::TrackedChildPid,
    _child: Child,
    stdout: ChildStdout,
    stdin: ChildStdin,
}

impl ChildStdioIo {
    fn new(child: Child, stdout: ChildStdout, stdin: ChildStdin) -> Self {
        let tracked = crate::ssh::TrackedChildPid::new(child.id());
        Self {
            _tracked: tracked,
            _child: child,
            stdout,
            stdin,
        }
    }
}

impl AsyncRead for ChildStdioIo {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.stdout).poll_read(cx, buf)
    }
}

impl AsyncWrite for ChildStdioIo {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut self.stdin).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.stdin).poll_flush(cx)
    }

    fn poll_shutdown(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
    ) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.stdin).poll_shutdown(cx)
    }
}

/// Multiplexed framed `herdr-core` JSON-RPC 2.0 + terminal stream client.
/// One connection carries channel 0 (JSON-RPC), the live `events.subscribe` channel,
/// and all attached terminal VT streams simultaneously.
#[derive(Clone)]
pub struct HerdrClient {
    #[allow(dead_code)]
    pub hello: HcHelloResult,
    writer_tx: mpsc::UnboundedSender<Frame>,
    pending: Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value>>>>>,
    channels: Arc<Mutex<HashMap<u32, mpsc::UnboundedSender<ChannelPacket>>>>,
    event_slot: Arc<Mutex<Option<(u32, mpsc::UnboundedSender<HcEventMsg>)>>>,
    /// Buffers frames arriving on a newly-allocated channel in the microseconds between
    /// the server sending the RPC reply on chan 0 and the caller registering the channel.
    early_frames: Arc<Mutex<HashMap<u32, Vec<(u8, Vec<u8>)>>>>,
    next_id: Arc<AtomicU64>,
}

pub struct AttachedHerdrTerminal {
    pub channel: u32,
    pub terminal: HcTerminal,
    pub rx: mpsc::UnboundedReceiver<ChannelPacket>,
}

/// Official open-source `herdr-app` (and Herdr Mobile) shared layout document name.
/// Retty uses this as its default write target for new sessions and `herdr-app`-origin sessions.
pub const HERDR_APP_DOC_NAME: &str = "herdr-app";

/// Sheprd (`Sheprd.app`) shared workspace/tab/split layout document name.
/// Retty reads this and writes back to it ONLY for sessions that originated in `sheprd.spaces`.
pub const SHEPRD_SPACES_DOC_NAME: &str = "sheprd.spaces";

/// Retty-specific sidecar metadata document name (peer resize owners, custom block labels,
/// floating layers, and legacy Retty-only sessions).
pub const RETTY_LAYOUT_DOC_NAME: &str = "retty-layout";

impl HerdrClient {
    /// Connect to a `herdr-core` daemon at `local://`, `unix:///path`, or `ssh://[user@]host[:port]`
    /// and complete the `hello {"framed": true, "generation": 1}` handshake.
    /// For `ssh://` targets, automatically falls back from Unix `sh` syntax to Windows-compatible
    /// `herdr-core` / `hc` commands (including `%LOCALAPPDATA%\Programs\herdr-core\herdr-core.exe`).
    pub async fn connect(url: &str) -> Result<Self> {
        if let Some(ssh_target) = url.strip_prefix("ssh://") {
            let dialects = ordered_herdr_ssh_dialects(ssh_target);
            let mut last_err: Option<anyhow::Error> = None;
            let mut saw_missing_command = false;
            for (idx, dialect) in dialects.iter().copied().enumerate() {
                let has_next = idx + 1 < dialects.len();
                let (io, stderr) = match open_ssh_herdr_with_cmd(ssh_target, dialect.command()).await {
                    Ok(pair) => pair,
                    Err(err) => return Err(err),
                };
                match Self::connect_with_io(url, io, stderr).await {
                    Ok(client) => {
                        remember_herdr_ssh_dialect(ssh_target, dialect);
                        return Ok(client);
                    }
                    Err((err, retryable)) => {
                        let err_str = format!("{err:#}");
                        if is_herdr_missing_command_stderr(&err_str) {
                            saw_missing_command = true;
                        }
                        if has_next && retryable {
                            log::debug!(
                                "herdr-core SSH dialect {:?} failed for {} ({err:#}); trying next dialect",
                                dialect,
                                ssh_target
                            );
                            last_err = Some(err);
                            continue;
                        }
                        if !retryable {
                            return Err(err);
                        }
                        last_err = Some(err);
                    }
                }
            }
            if saw_missing_command {
                return Err(anyhow!(
                    "SSH {url}: herdr-core was not found on this machine"
                ));
            }
            return Err(last_err.unwrap_or_else(|| anyhow!("SSH {url}: herdr-core connection failed")));
        }

        let (io, stderr) = open_herdr_io(url).await?;
        Self::connect_with_io(url, io, stderr)
            .await
            .map_err(|(err, _)| err)
    }

    async fn connect_with_io(
        url: &str,
        mut io: BoxedHerdrIo,
        mut stderr: Option<HerdrStderr>,
    ) -> std::result::Result<Self, (anyhow::Error, bool)> {
        // 1. Plain newline-delimited JSON-RPC `hello` requesting framed mode
        let hello_req = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "hello",
            "params": {
                "framed": true,
                "generation": 1
            }
        });
        let mut line = serde_json::to_vec(&hello_req).map_err(|e| (e.into(), false))?;
        line.push(b'\n');
        if let Err(err) = io.write_all(&line).await {
            let se = read_herdr_stderr(stderr.take()).await;
            if is_herdr_not_found_stderr(&se) {
                return Err((anyhow!("SSH {url}: herdr-core was not found on this machine"), false));
            }
            let retryable = !is_herdr_ssh_transport_or_auth_error(&se);
            if !se.is_empty() {
                return Err((anyhow!("SSH {url}:\n{se}"), retryable));
            }
            return Err((anyhow!(err).context("send herdr-core hello"), retryable));
        }
        if let Err(err) = io.flush().await {
            let se = read_herdr_stderr(stderr.take()).await;
            if is_herdr_not_found_stderr(&se) {
                return Err((anyhow!("SSH {url}: herdr-core was not found on this machine"), false));
            }
            let retryable = !is_herdr_ssh_transport_or_auth_error(&se);
            if !se.is_empty() {
                return Err((anyhow!("SSH {url}:\n{se}"), retryable));
            }
            return Err((err.into(), retryable));
        }

        let (read_half, mut write_half) = tokio::io::split(io);
        let mut reader = BufReader::new(read_half);
        let mut reply_line = String::new();
        let n = match reader.read_line(&mut reply_line).await {
            Ok(n) => n,
            Err(err) => {
                let se = read_herdr_stderr(stderr.take()).await;
                if is_herdr_not_found_stderr(&se) {
                    return Err((anyhow!("SSH {url}: herdr-core was not found on this machine"), false));
                }
                let retryable = !is_herdr_ssh_transport_or_auth_error(&se);
                if !se.is_empty() {
                    return Err((anyhow!("SSH {url}:\n{se}"), retryable));
                }
                return Err((anyhow!(err).context("read herdr-core hello reply"), retryable));
            }
        };
        if n == 0 {
            let se = read_herdr_stderr(stderr.take()).await;
            if is_herdr_not_found_stderr(&se) {
                return Err((anyhow!("SSH {url}: herdr-core was not found on this machine"), false));
            }
            let retryable = !is_herdr_ssh_transport_or_auth_error(&se);
            if !se.is_empty() {
                return Err((anyhow!("SSH {url}:\n{se}"), retryable));
            }
            return Err((anyhow!("herdr-core closed connection during hello"), retryable));
        }
        let reply: Value = match serde_json::from_str(reply_line.trim()) {
            Ok(v) => v,
            Err(err) => {
                let se = read_herdr_stderr(stderr.take()).await;
                if is_herdr_not_found_stderr(&se) {
                    return Err((anyhow!("SSH {url}: herdr-core was not found on this machine"), false));
                }
                let retryable = !is_herdr_ssh_transport_or_auth_error(&se);
                if !se.is_empty() {
                    return Err((
                        anyhow!(
                            "invalid herdr-core hello JSON: {}\n{se}",
                            reply_line.trim()
                        ),
                        retryable,
                    ));
                }
                return Err((
                    anyhow!(err).context(format!("invalid herdr-core hello JSON: {}", reply_line.trim())),
                    retryable,
                ));
            }
        };
        // Connected cleanly — drop stderr pipe handle (or keep it drained on background task if needed)
        drop(stderr);
        if let Some(err) = reply.get("error") {
            return Err((anyhow!("herdr-core hello failed: {err}"), false));
        }
        let hello: HcHelloResult = serde_json::from_value(
            reply
                .get("result")
                .cloned()
                .ok_or_else(|| (anyhow!("missing hello result"), false))?,
        )
        .map_err(|e| (e.into(), false))?;
        if !hello.framed {
            return Err((anyhow!("herdr-core declined framed mode"), false));
        }

        // 2. Switch to framed mode: spawn dedicated writer + reader tasks
        let (writer_tx, mut writer_rx) = mpsc::unbounded_channel::<Frame>();
        let pending: Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value>>>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let channels: Arc<Mutex<HashMap<u32, mpsc::UnboundedSender<ChannelPacket>>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let event_slot: Arc<Mutex<Option<(u32, mpsc::UnboundedSender<HcEventMsg>)>>> =
            Arc::new(Mutex::new(None));
        let early_frames: Arc<Mutex<HashMap<u32, Vec<(u8, Vec<u8>)>>>> =
            Arc::new(Mutex::new(HashMap::new()));

        // Writer task
        tokio::spawn(async move {
            while let Some(frame) = writer_rx.recv().await {
                let bytes = frame.encode();
                if write_half.write_all(&bytes).await.is_err() {
                    break;
                }
                if write_half.flush().await.is_err() {
                    break;
                }
            }
        });

        // Reader task
        let pending_r = pending.clone();
        let channels_r = channels.clone();
        let event_slot_r = event_slot.clone();
        let early_r = early_frames.clone();
        let credit_tx = writer_tx.clone();
        tokio::spawn(async move {
            let mut ev_buf = Vec::<u8>::new();
            let mut hdr = [0u8; FRAME_HEADER_LEN];

            loop {
                if reader.read_exact(&mut hdr).await.is_err() {
                    break;
                }
                let (chan, kind, len) = Frame::decode_header(&hdr);
                let mut payload = vec![0u8; len];
                if len > 0 && reader.read_exact(&mut payload).await.is_err() {
                    break;
                }

                // Channel 0: JSON-RPC 2.0 replies (framed payloads may omit trailing '\n')
                if chan == 0 {
                    if kind == FRAME_DATA {
                        for slice in payload.split(|&b| b == b'\n') {
                            let trimmed = trim_ascii_ws(slice);
                            if trimmed.is_empty() {
                                continue;
                            }
                            if let Ok(msg) = serde_json::from_slice::<Value>(trimmed) {
                                if let Some(id) = msg.get("id").and_then(|v| v.as_u64()) {
                                    let res = if let Some(err) = msg.get("error") {
                                        let m = err
                                            .get("message")
                                            .and_then(|v| v.as_str())
                                            .unwrap_or("rpc error");
                                        Err(anyhow!("{m}: {err}"))
                                    } else {
                                        Ok(msg.get("result").cloned().unwrap_or(Value::Null))
                                    };
                                    if let Some(tx) = pending_r.lock().await.remove(&id) {
                                        let _ = tx.send(res);
                                    }
                                }
                            }
                        }
                    }
                    continue;
                }

                // Event subscription channel
                let ev_target = {
                    let guard = event_slot_r.lock().await;
                    guard.as_ref().and_then(|(c, tx)| (*c == chan).then(|| tx.clone()))
                };
                if let Some(ev_tx) = ev_target {
                    if kind == FRAME_DATA {
                        if len > 0 {
                            let _ = credit_tx.send(Frame::credit(chan, len as u32));
                        }
                        ev_buf.extend_from_slice(&payload);
                        drain_event_lines(&mut ev_buf, &ev_tx);
                    } else if kind == FRAME_CLOSE {
                        let _ = event_slot_r.lock().await.take();
                    }
                    continue;
                }

                // Attached terminal stream channels
                let ch_tx = channels_r.lock().await.get(&chan).cloned();
                if let Some(tx) = ch_tx {
                    if kind == FRAME_DATA && len > 0 {
                        let _ = credit_tx.send(Frame::credit(chan, len as u32));
                    }
                    if deliver_channel_frame(kind, payload, &tx) {
                        channels_r.lock().await.remove(&chan);
                    }
                    continue;
                }

                // Early frame before caller registered the newly-allocated channel: buffer it!
                if kind == FRAME_DATA && len > 0 {
                    let _ = credit_tx.send(Frame::credit(chan, len as u32));
                }
                let mut early = early_r.lock().await;
                let entry = early.entry(chan).or_default();
                if entry.len() < 128 {
                    entry.push((kind, payload));
                }
            }

            // Connection closed: fail all pending RPCs and drop all channels
            let mut pend = pending_r.lock().await;
            for (_, tx) in pend.drain() {
                let _ = tx.send(Err(anyhow!("herdr-core disconnected")));
            }
            channels_r.lock().await.clear();
            early_r.lock().await.clear();
            event_slot_r.lock().await.take();
        });

        Ok(Self {
            hello,
            writer_tx,
            pending,
            channels,
            event_slot,
            early_frames,
            next_id: Arc::new(AtomicU64::new(2)),
        })
    }

    pub async fn call(&self, method: &str, params: Value) -> Result<Value> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().await.insert(id, tx);

        let mut payload = serde_json::to_vec(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        }))?;
        payload.push(b'\n');

        if self.writer_tx.send(Frame::data(0, payload)).is_err() {
            self.pending.lock().await.remove(&id);
            return Err(anyhow!("herdr-core connection closed"));
        }

        rx.await.map_err(|_| anyhow!("herdr-core RPC dropped"))?
    }

    pub async fn subscribe(&self) -> Result<(HcSubscribeResult, mpsc::UnboundedReceiver<HcEventMsg>)> {
        let (ev_tx, ev_rx) = mpsc::unbounded_channel();
        let val = self.call("events.subscribe", json!({})).await?;
        let sub: HcSubscribeResult = serde_json::from_value(val)?;
        if let Some(ch) = sub.channel {
            *self.event_slot.lock().await = Some((ch, ev_tx.clone()));
            if let Some(buffered) = self.early_frames.lock().await.remove(&ch) {
                let mut tmp = Vec::new();
                for (kind, payload) in buffered {
                    if kind == FRAME_DATA {
                        tmp.extend_from_slice(&payload);
                        drain_event_lines(&mut tmp, &ev_tx);
                    }
                }
            }
            // Pre-grant credit on the event channel so notifications flow smoothly
            let _ = self.writer_tx.send(Frame::credit(ch, 256 * 1024));
        }
        Ok((sub, ev_rx))
    }

    #[allow(dead_code)]
    pub async fn list_terminals(&self) -> Result<Vec<HcTerminal>> {
        let val = self.call("terminal.list", json!({})).await?;
        let list = val
            .get("terminals")
            .cloned()
            .unwrap_or_else(|| Value::Array(Vec::new()));
        Ok(serde_json::from_value(list)?)
    }

    pub async fn list_machines(&self) -> Result<Vec<HcMachineView>> {
        let val = self.call("machine.list", json!({})).await?;
        let res: HcMachineListResult = serde_json::from_value(val)?;
        Ok(res.machines)
    }

    pub async fn read_file(&self, path: &str) -> Result<String> {
        let val = self.call("file.read", json!({ "path": path })).await?;
        let res: HcFileReadResult = serde_json::from_value(val)?;
        Ok(res.text)
    }

    /// Write raw file bytes beside a live terminal via `terminal.put` (max 8 MB raw).
    /// Returns the path on the terminal's machine so the caller can paste it into the terminal.
    pub async fn put_terminal(&self, address: &str, name: &str, bytes: &[u8]) -> Result<String> {
        use base64::Engine;
        let data = base64::engine::general_purpose::STANDARD.encode(bytes);
        let val = self
            .call(
                "terminal.put",
                json!({
                    "terminal": address,
                    "name": name,
                    "data": data,
                }),
            )
            .await?;
        val.get("path")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(String::from)
            .ok_or_else(|| anyhow!("terminal.put returned no path"))
    }

    /// Run a one-shot command on the `herdr-core` machine without a PTY (`machine.exec`).
    /// Returns `(exit_code, stdout_bytes)`.
    pub async fn exec_command(&self, argv: &[&str], timeout_secs: u64) -> Result<(i32, Vec<u8>)> {
        use base64::Engine;
        let argv_vec: Vec<Value> = argv.iter().map(|s| Value::String((*s).to_string())).collect();
        let val = self
            .call(
                "machine.exec",
                json!({
                    "argv": argv_vec,
                    "timeout": timeout_secs.max(1),
                }),
            )
            .await?;
        let code = val
            .get("exit_code")
            .and_then(|v| v.as_i64())
            .unwrap_or(-1) as i32;
        let stdout = if let Some(b64) = val.get("stdout_base64").or_else(|| val.get("stdout")).and_then(|v| v.as_str()) {
            base64::engine::general_purpose::STANDARD
                .decode(b64)
                .unwrap_or_else(|_| b64.as_bytes().to_vec())
        } else {
            Vec::new()
        };
        Ok((code, stdout))
    }

    #[allow(dead_code)]
    pub async fn run_shell(
        &self,
        cwd: Option<&str>,
        cols: u16,
        rows: u16,
        display: Option<crate::theme::TerminalThemeSpec>,
    ) -> Result<HcTerminal> {
        self.run_shell_with_argv(cwd, &[], cols, rows, display).await
    }

    pub async fn run_shell_with_argv(
        &self,
        cwd: Option<&str>,
        argv: &[String],
        cols: u16,
        rows: u16,
        display: Option<crate::theme::TerminalThemeSpec>,
    ) -> Result<HcTerminal> {
        let mut params = json!({
            "size": { "cols": cols.max(10), "rows": rows.max(4) },
        });
        if !argv.is_empty() {
            params["argv"] = Value::Array(argv.iter().cloned().map(Value::String).collect());
        }
        if let Some(dir) = cwd.filter(|s| !s.trim().is_empty()) {
            params["cwd"] = Value::String(dir.to_string());
        }
        if let Some(th) = display {
            params["display"] = json!({
                "fg": th.fg_hex(),
                "bg": th.bg_hex(),
                "cursor": th.cursor_hex(),
            });
        }
        let val = self.call("terminal.run", params).await?;
        Ok(serde_json::from_value(val)?)
    }

    pub async fn kill_and_rm(&self, address: &str) -> Result<()> {
        let _ = self.call("terminal.kill", json!({ "terminal": address })).await;
        // `terminal.kill` delivers SIGHUP asynchronously and `terminal.rm` only accepts finished
        // terminals; retry briefly so the closed terminal is cleanly removed instead of lingering
        // in `herdr-core` as a finished zombie.
        for attempt in 0..6 {
            match self.call("terminal.rm", json!({ "terminal": address })).await {
                Ok(_) => break,
                Err(err) => {
                    let msg = err.to_string().to_ascii_lowercase();
                    if msg.contains("not found") || msg.contains("no such") || msg.contains("unknown") {
                        break;
                    }
                    if attempt < 5 {
                        tokio::time::sleep(std::time::Duration::from_millis(80)).await;
                    }
                }
            }
        }
        Ok(())
    }

    pub async fn rm_finished(&self, address: &str) {
        let _ = self.call("terminal.rm", json!({ "terminal": address })).await;
    }

    pub async fn attach_terminal(
        &self,
        address: &str,
        cols: u16,
        rows: u16,
        history: usize,
        display: Option<crate::theme::TerminalThemeSpec>,
    ) -> Result<AttachedHerdrTerminal> {
        let mut params = json!({
            "terminal": address,
            "cols": cols.max(10),
            "rows": rows.max(4),
            "history": history,
            "resize_notifications": true,
        });
        if let Some(th) = display {
            params["display"] = json!({
                "fg": th.fg_hex(),
                "bg": th.bg_hex(),
                "cursor": th.cursor_hex(),
            });
        }
        let val = self.call("terminal.attach", params).await?;
        let att: HcAttachResult = serde_json::from_value(val)?;
        let (tx, rx) = mpsc::unbounded_channel();
        let buffered = self.early_frames.lock().await.remove(&att.channel);
        let mut already_closed = false;
        if let Some(frames) = buffered {
            for (kind, payload) in frames {
                if deliver_channel_frame(kind, payload, &tx) {
                    already_closed = true;
                }
            }
        }
        if !already_closed {
            self.channels.lock().await.insert(att.channel, tx);
            // Grant initial receive credit so initial paint + live output flow immediately
            let _ = self.writer_tx.send(Frame::credit(att.channel, 512 * 1024));
        }
        Ok(AttachedHerdrTerminal {
            channel: att.channel,
            terminal: att.terminal,
            rx,
        })
    }

    pub fn send_data(&self, channel: u32, bytes: &[u8]) {
        if !bytes.is_empty() {
            let _ = self.writer_tx.send(Frame::data(channel, bytes.to_vec()));
        }
    }

    pub fn send_resize(&self, channel: u32, cols: u16, rows: u16) {
        let _ = self
            .writer_tx
            .send(Frame::resize(channel, cols.max(2), rows.max(2)));
    }

    pub fn send_facts(&self, channel: u32, theme: crate::theme::TerminalThemeSpec) {
        let payload = serde_json::to_vec(&json!({
            "fg": theme.fg_hex(),
            "bg": theme.bg_hex(),
            "cursor": theme.cursor_hex(),
        }));
        if let Ok(bytes) = payload {
            let _ = self.writer_tx.send(Frame::facts(channel, bytes));
        }
    }

    pub fn send_close(&self, channel: u32) {
        let _ = self.writer_tx.send(Frame::close(channel));
    }

    /// Read an opaque JSON document (`doc.get`) and its monotonic version (`0` if never written).
    pub async fn doc_get(&self, name: &str) -> Result<(u64, Option<Value>)> {
        let val = self.call("doc.get", json!({ "name": name })).await?;
        let version = val.get("version").and_then(|v| v.as_u64()).unwrap_or(0);
        let value = val.get("value").cloned().filter(|v| !v.is_null());
        Ok((version, value))
    }

    /// Atomically write an opaque JSON document (`doc.set`) using optimistic concurrency on `version`.
    /// Passing `Value::Null` deletes the document while retaining its version.
    /// Returns the new document version on success.
    pub async fn doc_set(&self, name: &str, version: u64, value: Value) -> Result<u64> {
        let val = self
            .call(
                "doc.set",
                json!({
                    "name": name,
                    "version": version,
                    "value": value,
                }),
            )
            .await?;
        Ok(val
            .get("version")
            .and_then(|v| v.as_u64())
            .unwrap_or(version.saturating_add(1)))
    }

    /// Set one or more key/value labels on a `herdr-core` terminal (`terminal.label`),
    /// such as `herdr.seen` or `where`.
    pub async fn set_terminal_labels(
        &self,
        address: &str,
        labels: HashMap<String, String>,
    ) -> Result<()> {
        if labels.is_empty() {
            return Ok(());
        }
        let _ = self
            .call(
                "terminal.label",
                json!({
                    "terminal": address,
                    "labels": labels,
                }),
            )
            .await?;
        Ok(())
    }
}

fn trim_ascii_ws(mut s: &[u8]) -> &[u8] {
    while let Some(&first) = s.first() {
        if first.is_ascii_whitespace() {
            s = &s[1..];
        } else {
            break;
        }
    }
    while let Some(&last) = s.last() {
        if last.is_ascii_whitespace() {
            s = &s[..s.len() - 1];
        } else {
            break;
        }
    }
    s
}

fn deliver_channel_frame(
    kind: u8,
    payload: Vec<u8>,
    tx: &mpsc::UnboundedSender<ChannelPacket>,
) -> bool {
    match kind {
        FRAME_DATA => {
            let _ = tx.send(ChannelPacket::Data(payload));
            false
        }
        FRAME_RESIZE if payload.len() >= 4 => {
            let cols = u16::from_le_bytes([payload[0], payload[1]]);
            let rows = u16::from_le_bytes([payload[2], payload[3]]);
            let _ = tx.send(ChannelPacket::Resize { cols, rows });
            false
        }
        FRAME_CLOSE => {
            let reason = String::from_utf8(payload).ok();
            let _ = tx.send(ChannelPacket::Close(reason));
            true
        }
        _ => false,
    }
}

fn drain_event_lines(buf: &mut Vec<u8>, ev_tx: &mpsc::UnboundedSender<HcEventMsg>) {
    while let Some(nl) = buf.iter().position(|&b| b == b'\n') {
        let line_bytes: Vec<u8> = buf.drain(..=nl).collect();
        if let Some(parsed) = parse_event_line(&line_bytes) {
            let _ = ev_tx.send(parsed);
        }
    }
    // Also handle single complete JSON object framed without trailing '\n'
    let trimmed = trim_ascii_ws(buf);
    if !trimmed.is_empty() && trimmed.first() == Some(&b'{') && trimmed.last() == Some(&b'}') {
        if let Some(parsed) = parse_event_line(trimmed) {
            buf.clear();
            let _ = ev_tx.send(parsed);
        }
    }
}

fn parse_event_line(line: &[u8]) -> Option<HcEventMsg> {
    let v: Value = serde_json::from_slice(line).ok()?;
    let method = v.get("method").and_then(|m| m.as_str())?;
    let params = v.get("params").cloned().unwrap_or(Value::Null);
    match method {
        "event" => {
            let event_type = params.get("type").and_then(|t| t.as_str())?.to_string();
            let terminal = params
                .get("terminal")
                .and_then(|t| t.as_str())
                .map(String::from);
            let seq = params.get("seq").and_then(|s| s.as_u64()).unwrap_or(0);
            let data = params.get("data").cloned().unwrap_or(Value::Null);
            Some(HcEventMsg::Event {
                event_type,
                terminal,
                seq,
                data,
            })
        }
        "missed" => {
            let seq = params.get("seq").and_then(|s| s.as_u64()).unwrap_or(0);
            let terminals: Vec<HcTerminal> = params
                .get("terminals")
                .cloned()
                .and_then(|t| serde_json::from_value(t).ok())
                .unwrap_or_default();
            Some(HcEventMsg::Missed { seq, terminals })
        }
        "heartbeat" => Some(HcEventMsg::Heartbeat),
        _ => None,
    }
}

/// Detect whether local `herdr-core` (`hc` / `herdr-core` binary or default socket) is available on this machine.
pub fn local_herdr_available() -> bool {
    #[cfg(unix)]
    if let Some(sock) = default_local_socket_path() {
        if sock.exists() {
            return true;
        }
    }
    find_local_hc_binary().is_some()
}

/// Detect whether a local `herdr-core` daemon is actively running on this machine right now
/// (without spawning any subprocess or auto-starting a daemon).
pub fn local_herdr_running() -> bool {
    #[cfg(unix)]
    {
        if let Some(sock) = default_local_socket_path() {
            if sock.exists() && std::os::unix::net::UnixStream::connect(&sock).is_ok() {
                return true;
            }
        }
        false
    }
    #[cfg(not(unix))]
    {
        if std::path::Path::new(r"\\.\pipe\herdr-core-default").exists() {
            return true;
        }
        if let Some(local_app) = dirs::data_local_dir() {
            if local_app
                .join("herdr-core")
                .join("default")
                .join("default.sock")
                .exists()
            {
                return true;
            }
        }
        if let Some(home) = dirs::home_dir() {
            if home
                .join(".local")
                .join("state")
                .join("herdr-core")
                .join("default")
                .join("default.sock")
                .exists()
            {
                return true;
            }
        }
        false
    }
}

#[cfg(unix)]
fn default_local_socket_path() -> Option<PathBuf> {
    let xdg_candidate = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .map(|base| base.join("herdr-core").join("default").join("default.sock"));
    if let Some(ref p) = xdg_candidate {
        if p.exists() {
            return Some(p.clone());
        }
    }
    // Inside Flatpak, XDG_STATE_HOME points to ~/.var/app/<id>/.local/state while the host
    // herdr-core daemon listens under ~/.local/state/herdr-core/default/default.sock.
    let home_candidate = dirs::home_dir()
        .map(|h| h.join(".local").join("state").join("herdr-core").join("default").join("default.sock"));
    if let Some(ref p) = home_candidate {
        if p.exists() {
            return Some(p.clone());
        }
    }
    xdg_candidate.or(home_candidate)
}

fn find_local_hc_binary() -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(home) = dirs::home_dir() {
        candidates.push(home.join(".local/bin/hc"));
        candidates.push(home.join(".local/bin/herdr-core"));
    }
    #[cfg(target_os = "macos")]
    {
        candidates.push(PathBuf::from("/opt/homebrew/bin/hc"));
        candidates.push(PathBuf::from("/opt/homebrew/bin/herdr-core"));
        candidates.push(PathBuf::from("/usr/local/bin/hc"));
        candidates.push(PathBuf::from(
            "/Applications/Sheprd.app/Contents/MacOS/herdr-core",
        ));
    }
    #[cfg(target_os = "windows")]
    {
        if let Some(local_app) = dirs::data_local_dir() {
            candidates.push(local_app.join("Programs").join("herdr-core").join("hc.exe"));
            candidates.push(local_app.join("Programs").join("herdr-core").join("herdr-core.exe"));
            candidates.push(local_app.join("herdr-core").join("hc.exe"));
            candidates.push(local_app.join("herdr-core").join("herdr-core.exe"));
        }
    }
    for p in candidates {
        if p.exists() {
            return Some(p);
        }
    }
    if let Ok(path_env) = std::env::var("PATH") {
        let exe = if cfg!(windows) { ".exe" } else { "" };
        for dir in std::env::split_paths(&path_env) {
            for name in [format!("hc{exe}"), format!("herdr-core{exe}")] {
                let p = dir.join(name);
                if p.exists() {
                    return Some(p);
                }
            }
        }
    }
    None
}

enum HerdrStderr {
    #[cfg(not(feature = "mobile-ssh"))]
    Child(tokio::process::ChildStderr),
    #[cfg(feature = "mobile-ssh")]
    Russh(Arc<StdMutex<Vec<u8>>>),
}

async fn read_herdr_stderr(stderr: Option<HerdrStderr>) -> String {
    match stderr {
        None => String::new(),
        #[cfg(not(feature = "mobile-ssh"))]
        Some(HerdrStderr::Child(se)) => crate::ssh::read_ssh_stderr_log(Some(se)).await,
        #[cfg(feature = "mobile-ssh")]
        Some(HerdrStderr::Russh(buf)) => crate::ssh_russh::read_russh_stderr_log(&buf).await,
    }
}

async fn open_herdr_io(url: &str) -> Result<(BoxedHerdrIo, Option<HerdrStderr>)> {
    if url.starts_with("local://") {
        return open_local_herdr().await.map(|io| (io, None));
    }
    #[cfg(unix)]
    if let Some(sock) = url.strip_prefix("unix://") {
        let stream = tokio::net::UnixStream::connect(sock)
            .await
            .with_context(|| format!("connect herdr-core unix socket {sock}"))?;
        return Ok((Box::pin(stream), None));
    }
    if let Some(ssh_target) = url.strip_prefix("ssh://") {
        return open_ssh_herdr_with_cmd(ssh_target, REMOTE_HERDR_CONNECT_CMD_UNIX).await;
    }
    Err(anyhow!(
        "Unsupported herdr-core URL: {url} (use ssh://user@host, local://, or unix://)"
    ))
}

async fn open_local_herdr() -> Result<BoxedHerdrIo> {
    // Prefer direct Unix socket on macOS/Linux when daemon is already running (zero subprocess overhead)
    #[cfg(unix)]
    if let Some(sock) = default_local_socket_path() {
        if sock.exists() {
            if let Ok(stream) = tokio::net::UnixStream::connect(&sock).await {
                return Ok(Box::pin(stream));
            }
        }
    }

    // Fallback (and primary path on Windows): spawn `hc connect` / `herdr-core connect`
    let bin = find_local_hc_binary()
        .ok_or_else(|| anyhow!("Could not find local `hc` or `herdr-core` binary"))?;
    let mut cmd = Command::new(&bin);
    cmd.arg("connect")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    #[cfg(target_os = "windows")]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = cmd
        .spawn()
        .with_context(|| format!("spawn {} connect", bin.display()))?;
    let stdin = child.stdin.take().ok_or_else(|| anyhow!("missing stdin"))?;
    let stdout = child.stdout.take().ok_or_else(|| anyhow!("missing stdout"))?;
    Ok(Box::pin(ChildStdioIo::new(child, stdout, stdin)))
}

const REMOTE_HERDR_CONNECT_CMD_UNIX: &str =
    "export PATH=\"$HOME/.local/bin:/opt/homebrew/bin:/usr/local/bin:$PATH\"; \
     if command -v hc >/dev/null 2>&1; then exec hc connect; \
     elif command -v herdr-core >/dev/null 2>&1; then exec herdr-core connect; \
     else echo 'herdr-core/hc not found on remote PATH' >&2; exit 127; fi";

/// Direct invocation that works on Windows (`cmd.exe` and PowerShell) as well as Unix when on `PATH`.
const REMOTE_HERDR_CONNECT_CMD_DIRECT_HERDR: &str = "herdr-core connect";
const REMOTE_HERDR_CONNECT_CMD_DIRECT_HC: &str = "hc connect";

/// Windows `cmd.exe` fallbacks when `herdr-core.exe` / `hc.exe` is in `%LOCALAPPDATA%\Programs\herdr-core`.
const REMOTE_HERDR_CONNECT_CMD_WIN_CMD_HERDR: &str =
    "\"%LOCALAPPDATA%\\Programs\\herdr-core\\herdr-core.exe\" connect";
const REMOTE_HERDR_CONNECT_CMD_WIN_CMD_HC: &str =
    "\"%LOCALAPPDATA%\\Programs\\herdr-core\\hc.exe\" connect";

/// Windows PowerShell fallback when OpenSSH's DefaultShell is PowerShell and binary is not on `PATH`.
const REMOTE_HERDR_CONNECT_CMD_WIN_PS_HERDR: &str =
    "& \"$env:LOCALAPPDATA\\Programs\\herdr-core\\herdr-core.exe\" connect";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HerdrSshDialect {
    UnixSh,
    DirectHerdrCore,
    DirectHc,
    WindowsCmdProgramsHerdrCore,
    WindowsCmdProgramsHc,
    WindowsPsProgramsHerdrCore,
}

impl HerdrSshDialect {
    const ALL: [Self; 6] = [
        Self::UnixSh,
        Self::DirectHerdrCore,
        Self::DirectHc,
        Self::WindowsCmdProgramsHerdrCore,
        Self::WindowsCmdProgramsHc,
        Self::WindowsPsProgramsHerdrCore,
    ];

    fn command(self) -> &'static str {
        match self {
            Self::UnixSh => REMOTE_HERDR_CONNECT_CMD_UNIX,
            Self::DirectHerdrCore => REMOTE_HERDR_CONNECT_CMD_DIRECT_HERDR,
            Self::DirectHc => REMOTE_HERDR_CONNECT_CMD_DIRECT_HC,
            Self::WindowsCmdProgramsHerdrCore => REMOTE_HERDR_CONNECT_CMD_WIN_CMD_HERDR,
            Self::WindowsCmdProgramsHc => REMOTE_HERDR_CONNECT_CMD_WIN_CMD_HC,
            Self::WindowsPsProgramsHerdrCore => REMOTE_HERDR_CONNECT_CMD_WIN_PS_HERDR,
        }
    }
}

fn herdr_ssh_dialect_cache() -> &'static StdMutex<HashMap<String, HerdrSshDialect>> {
    static CACHE: OnceLock<StdMutex<HashMap<String, HerdrSshDialect>>> = OnceLock::new();
    CACHE.get_or_init(|| StdMutex::new(HashMap::new()))
}

fn herdr_dialect_cache_key(ssh_target_raw: &str) -> String {
    ssh_target_raw.trim().to_ascii_lowercase()
}

fn ordered_herdr_ssh_dialects(ssh_target_raw: &str) -> Vec<HerdrSshDialect> {
    let cached = herdr_ssh_dialect_cache()
        .lock()
        .ok()
        .and_then(|m| m.get(&herdr_dialect_cache_key(ssh_target_raw)).copied());
    let mut order = Vec::with_capacity(HerdrSshDialect::ALL.len());
    if let Some(d) = cached {
        order.push(d);
    }
    for d in HerdrSshDialect::ALL {
        if !order.contains(&d) {
            order.push(d);
        }
    }
    order
}

fn remember_herdr_ssh_dialect(ssh_target_raw: &str, dialect: HerdrSshDialect) {
    if let Ok(mut m) = herdr_ssh_dialect_cache().lock() {
        m.insert(herdr_dialect_cache_key(ssh_target_raw), dialect);
    }
}

fn is_herdr_not_found_stderr(stderr_text: &str) -> bool {
    let low = stderr_text.to_ascii_lowercase();
    low.contains("herdr-core/hc not found on remote path")
        || low.contains("herdr-core was not found on this machine")
}

fn is_herdr_missing_command_stderr(stderr_text: &str) -> bool {
    let low = stderr_text.to_ascii_lowercase();
    [
        "herdr-core/hc not found on remote path",
        "herdr-core was not found on this machine",
        "is not recognized",
        "cannot find the path specified",
        "commandnotfoundexception",
        "objectnotfound",
        "command not found",
        "no such file or directory",
    ]
    .iter()
    .any(|needle| low.contains(needle))
}

fn is_herdr_ssh_transport_or_auth_error(stderr_text: &str) -> bool {
    let low = stderr_text.to_ascii_lowercase();
    [
        "permission denied",
        "authentication failed",
        "too many authentication failures",
        "connection refused",
        "connection timed out",
        "operation timed out",
        "could not resolve hostname",
        "nodename nor servname",
        "no route to host",
        "network is unreachable",
        "host key verification failed",
        "kex_exchange_identification",
        "bad configuration option",
    ]
    .iter()
    .any(|needle| low.contains(needle))
}

async fn open_ssh_herdr_with_cmd(
    ssh_target_raw: &str,
    remote_cmd: &str,
) -> Result<(BoxedHerdrIo, Option<HerdrStderr>)> {
    #[cfg(feature = "mobile-ssh")]
    {
        let (stream, stderr_buf) =
            crate::ssh_russh::exec_stream_with_stderr(ssh_target_raw, remote_cmd).await?;
        return Ok((Box::pin(stream), Some(HerdrStderr::Russh(stderr_buf))));
    }

    #[cfg(not(feature = "mobile-ssh"))]
    {
        let (ssh_target, jump_host) = crate::config::split_ssh_authority_and_jump(ssh_target_raw);
        let (user, host, port) = parse_ssh_target(ssh_target)?;
        let mut cmd = Command::new("ssh");
        cmd.arg("-T")
            .arg("-o")
            .arg("ConnectTimeout=10")
            .arg("-o")
            .arg("ServerAliveInterval=15")
            .arg("-o")
            .arg("ServerAliveCountMax=3")
            .arg("-o")
            .arg("IPQoS=none");
        crate::ssh::configure_ssh_auth(&mut cmd, ssh_target_raw);

        if let Some(jump) = jump_host {
            let norm_jump = crate::config::normalize_jump_host(jump)
                .map_err(|e| anyhow!(e))?;
            if let Some(j) = norm_jump {
                cmd.arg("-J").arg(j);
            }
        }

        #[cfg(unix)]
        {
            if let Some(ctl_path) = crate::ssh::ssh_control_path_for("hc", ssh_target_raw) {
                cmd.arg("-o")
                    .arg("ControlMaster=auto")
                    .arg("-o")
                    .arg("ControlPersist=120s")
                    .arg("-o")
                    .arg(format!("ControlPath={}", ctl_path.display()));
            }
        }

        if let Some(p) = port {
            cmd.arg("-p").arg(p.to_string());
        }
        let dest = match user {
            Some(u) => format!("{u}@{host}"),
            None => host,
        };
        cmd.arg(&dest).arg(remote_cmd);
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(target_os = "windows")]
        {
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }

        let mut child = cmd
            .spawn()
            .with_context(|| format!("spawn ssh {dest} hc connect"))?;
        let stdin = child.stdin.take().ok_or_else(|| anyhow!("missing ssh stdin"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| anyhow!("missing ssh stdout"))?;
        let stderr = child.stderr.take().map(HerdrStderr::Child);
        Ok((
            Box::pin(ChildStdioIo::new(child, stdout, stdin)),
            stderr,
        ))
    }
}

#[cfg(not(feature = "mobile-ssh"))]
fn parse_ssh_target(raw: &str) -> Result<(Option<String>, String, Option<u16>)> {
    let trimmed = raw.trim().trim_end_matches('/');
    let (user, hostport) = match trimmed.split_once('@') {
        Some((u, hp)) if !u.is_empty() && !hp.is_empty() => (Some(u.to_string()), hp),
        None => (None, trimmed),
        _ => return Err(anyhow!("invalid ssh target: {raw}")),
    };
    let (host, port) = if let Some(rest) = hostport.strip_prefix('[') {
        let (h, tail) = rest
            .split_once(']')
            .ok_or_else(|| anyhow!("unclosed IPv6 bracket in ssh://{raw}"))?;
        let port = if let Some(p) = tail.strip_prefix(':') {
            Some(p.parse::<u16>().context("invalid ssh port")?)
        } else {
            None
        };
        (h.to_string(), port)
    } else if let Some((h, p)) = hostport.rsplit_once(':') {
        (h.to_string(), Some(p.parse::<u16>().context("invalid ssh port")?))
    } else {
        (hostport.to_string(), None)
    };
    if host.is_empty() {
        return Err(anyhow!("empty host in ssh://{raw}"));
    }
    Ok((user, host, port))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vt::VtTerminal;
    use tokio::time::{timeout, Duration};

    #[tokio::test]
    async fn live_local_herdr_core_end_to_end_stream_input_resize_and_vt_render() {
        if !local_herdr_available() {
            eprintln!("skipping live herdr-core test (no local herdr-core installed)");
            return;
        }

        let client = HerdrClient::connect("local://")
            .await
            .expect("connect to local herdr-core");
        assert!(client.hello.framed);

        let (sub, mut ev_rx) = client.subscribe().await.expect("subscribe");
        assert!(sub.channel.is_some());

        // Spawn a temporary shell on local herdr-core with auto-remove on exit
        let run_params = if cfg!(windows) {
            json!({
                "size": { "cols": 80, "rows": 24 },
                "rm": true
            })
        } else {
            json!({
                "argv": ["/bin/sh"],
                "size": { "cols": 80, "rows": 24 },
                "rm": true
            })
        };
        let created = client
            .call("terminal.run", run_params)
            .await
            .expect("spawn temporary shell");
        let term: HcTerminal = serde_json::from_value(created).expect("parse HcTerminal");
        let addr = term.address.clone();

        // Attach to it, send resize + command input + live theme FACTS, and verify output renders in libghostty-vt
        let mut attached = client
            .attach_terminal(&addr, 96, 28, 100, None)
            .await
            .expect("attach terminal");
        client.send_facts(
            attached.channel,
            crate::theme::Theme::REX_LIGHT.terminal_spec(),
        );
        client.send_resize(attached.channel, 100, 30);
        // Wait briefly for Windows PowerShell/ConPTY prompt initialization if needed
        if cfg!(windows) {
            tokio::time::sleep(Duration::from_millis(600)).await;
        }
        client.send_data(attached.channel, b"echo RETTY_HERDR_LOCAL_TEST_OK\r");

        let mut vt = VtTerminal::new(100, 30).expect("libghostty vt");
        let mut saw_marker = false;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(if cfg!(windows) { 10 } else { 5 });
        while tokio::time::Instant::now() < deadline {
            match timeout(Duration::from_millis(250), attached.rx.recv()).await {
                Ok(Some(ChannelPacket::Data(bytes))) => {
                    vt.write(&bytes);
                    if let Some(frame) = vt.render() {
                        if frame.plain_text().contains("RETTY_HERDR_LOCAL_TEST_OK") {
                            saw_marker = true;
                            break;
                        }
                    }
                }
                Ok(Some(ChannelPacket::Close(_))) | Ok(None) => break,
                _ => {}
            }
        }

        // Also confirm we received live events on the subscribe channel
        let mut saw_event = false;
        while let Ok(ev) = ev_rx.try_recv() {
            if let HcEventMsg::Event { terminal, .. } = ev {
                if terminal.as_deref() == Some(addr.as_str()) {
                    saw_event = true;
                }
            }
        }

        // Clean up temporary terminal
        client.send_close(attached.channel);
        let _ = client.kill_and_rm(&addr).await;

        assert!(saw_marker, "expected libghostty-vt to render RETTY_HERDR_LOCAL_TEST_OK from herdr-core");
        assert!(saw_event, "expected live events for {addr} on herdr-core events.subscribe");
    }

    #[tokio::test]
    async fn live_local_herdr_core_doc_set_broadcasts_doc_event_to_second_client() {
        if !local_herdr_available() {
            return;
        }
        let client_a = HerdrClient::connect("local://")
            .await
            .expect("connect client A");
        let client_b = HerdrClient::connect("local://")
            .await
            .expect("connect client B");
        let (_sub_b, mut ev_rx_b) = client_b.subscribe().await.expect("subscribe client B");

        let doc_name = format!(
            "retty-test-{}",
            &uuid::Uuid::new_v4().simple().to_string()[..8]
        );
        let (v0, initial) = client_a.doc_get(&doc_name).await.expect("doc_get initial");
        assert!(initial.is_none());

        let payload = json!({
            "sessions": [{ "session_id": "hc-s-sync", "label": "Synced Session" }]
        });
        let v1 = client_a
            .doc_set(&doc_name, v0, payload.clone())
            .await
            .expect("doc_set from A");
        assert!(v1 > v0);

        // Client B should receive a live `"doc"` event on `events.subscribe`
        let mut saw_doc_event = false;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        while tokio::time::Instant::now() < deadline {
            match timeout(Duration::from_millis(250), ev_rx_b.recv()).await {
                Ok(Some(HcEventMsg::Event {
                    event_type, data, ..
                })) if event_type == "doc" => {
                    let name_matches = data
                        .get("name")
                        .and_then(|v| v.as_str())
                        .map(|n| n == doc_name)
                        .unwrap_or(true);
                    if name_matches {
                        saw_doc_event = true;
                        break;
                    }
                }
                Ok(Some(_)) => {}
                _ => break,
            }
        }

        // Client B reads back the exact synced payload via `doc.get`
        let (vb, val_b) = client_b.doc_get(&doc_name).await.expect("doc_get from B");
        // Clean up temporary test doc
        let _ = client_a.doc_set(&doc_name, v1, Value::Null).await;

        assert!(saw_doc_event, "expected Client B to receive live `doc` event");
        assert_eq!(vb, v1);
        assert_eq!(val_b, Some(payload));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn live_local_herdr_core_notifies_terminal_process_on_theme_change() {
        if !local_herdr_available() {
            return;
        }
        let client = HerdrClient::connect("local://")
            .await
            .expect("connect to local herdr-core");

        // Shell enables DEC mode 2031 and prints the unsolicited CSI ? 997 color-scheme report it receives!
        let cmd = r#"stty -echo raw; printf '\033[?2031hREADY\r\n'; dd bs=32 count=1 2>/dev/null | cat -v; printf '\r\nEND\r\n'; exit 0"#;
        let dark = crate::theme::Theme::REX_DARK.terminal_spec();
        let light = crate::theme::Theme::GITHUB_LIGHT.terminal_spec();
        let created = client
            .call(
                "terminal.run",
                json!({
                    "argv": ["/bin/sh", "-c", cmd],
                    "display": { "fg": dark.fg_hex(), "bg": dark.bg_hex(), "cursor": dark.cursor_hex() },
                    "rm": true
                }),
            )
            .await
            .expect("spawn theme test shell");
        let term: HcTerminal = serde_json::from_value(created).unwrap();
        let addr = term.address.clone();

        let mut attached = client
            .attach_terminal(&addr, 80, 24, 50, Some(dark))
            .await
            .expect("attach theme test shell");

        let mut output = String::new();
        let mut sent_light = false;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
        while tokio::time::Instant::now() < deadline {
            match timeout(Duration::from_millis(200), attached.rx.recv()).await {
                Ok(Some(ChannelPacket::Data(bytes))) => {
                    output.push_str(&String::from_utf8_lossy(&bytes));
                    if !sent_light && output.contains("READY") {
                        sent_light = true;
                        client.send_facts(attached.channel, light);
                    }
                    if output.contains("[?997;2n") {
                        break;
                    }
                }
                Ok(Some(ChannelPacket::Close(_))) | Ok(None) => break,
                _ => {}
            }
        }
        client.send_close(attached.channel);
        let _ = client.kill_and_rm(&addr).await;

        assert!(
            output.contains("[?997;2n"),
            "expected terminal process to receive light color scheme report CSI ? 997 ; 2 n, got: {output:?}"
        );
    }

    #[test]
    fn herdr_ssh_dialect_fallback_and_cache() {
        let host = "test-herdr-win@192.0.2.88";
        let initial = ordered_herdr_ssh_dialects(host);
        assert_eq!(initial[0], HerdrSshDialect::UnixSh);
        assert!(initial.contains(&HerdrSshDialect::WindowsCmdProgramsHerdrCore));
        assert!(HerdrSshDialect::WindowsCmdProgramsHerdrCore
            .command()
            .contains("%LOCALAPPDATA%\\Programs\\herdr-core\\herdr-core.exe"));

        remember_herdr_ssh_dialect(host, HerdrSshDialect::WindowsCmdProgramsHerdrCore);
        let cached = ordered_herdr_ssh_dialects(host);
        assert_eq!(cached[0], HerdrSshDialect::WindowsCmdProgramsHerdrCore);
        assert_eq!(cached.len(), HerdrSshDialect::ALL.len());

        assert!(is_herdr_ssh_transport_or_auth_error(
            "zfu@192.168.23.4: Permission denied (publickey)."
        ));
        assert!(!is_herdr_ssh_transport_or_auth_error(
            "'export' is not recognized as an internal or external command"
        ));
    }

    #[test]
    fn herdr_not_found_stderr_stops_dialect_retry() {
        assert!(is_herdr_not_found_stderr(
            "herdr-core/hc not found on remote PATH"
        ));
        assert!(is_herdr_not_found_stderr(
            "SSH ssh://hk: herdr-core was not found on this machine"
        ));
        assert!(!is_herdr_not_found_stderr(
            "'export' is not recognized as an internal or external command"
        ));
        assert!(is_herdr_missing_command_stderr(
            "'herdr-core' is not recognized as an internal or external command"
        ));
        assert!(!is_herdr_missing_command_stderr(
            "Permission denied (publickey)."
        ));
    }

    #[tokio::test]
    async fn herdr_windows_cmd_garbage_hello_is_retryable() {
        let (client_io, mut server_io) = tokio::io::duplex(4096);
        tokio::spawn(async move {
            let _ = server_io
                .write_all(
                    b"'export' is not recognized as an internal or external command,\r\noperable program or batch file.\r\n",
                )
                .await;
            let _ = server_io.shutdown().await;
        });

        let (_, retryable) = HerdrClient::connect_with_io("ssh://test@win", Box::pin(client_io), None)
            .await
            .err()
            .expect("expected invalid hello JSON error");
        assert!(retryable, "expected dialect mismatch hello error to be retryable");
    }

    #[tokio::test]
    #[ignore]
    async fn live_ssh_herdr_connect_smoke() {
        let url = std::env::var("RETTY_TEST_HERDR_SSH_URL")
            .expect("set RETTY_TEST_HERDR_SSH_URL=ssh://user@host");
        let target = url.strip_prefix("ssh://").expect("must start with ssh://");
        let client1 = HerdrClient::connect(&url)
            .await
            .expect("first HerdrClient::connect failed");
        assert!(client1.hello.framed);
        let cached = ordered_herdr_ssh_dialects(target)[0];
        println!(
            "Connected to herdr-core at {url} ({}) using dialect: {cached:?}",
            client1.hello.core.name
        );
        let client2 = HerdrClient::connect(&url)
            .await
            .expect("second (cached) HerdrClient::connect failed");
        assert!(client2.hello.framed);
    }
}
