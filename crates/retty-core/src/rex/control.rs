use crate::rex::protocol::{ControlEvent, RexErrorBody, Welcome, API_REVISION, CONTROL_PROTOCOL};
use crate::rex::transport::connect_ws;
use anyhow::{anyhow, Result};
use futures_util::{SinkExt, StreamExt};
use serde::de::DeserializeOwned;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use tokio::sync::{mpsc, oneshot, Mutex};
use tokio::time::{timeout, Duration};
use tokio_tungstenite::tungstenite::Message;

static MACHINE_LABEL_OVERRIDE: OnceLock<std::sync::RwLock<Option<String>>> = OnceLock::new();

/// Override the machine/device label reported in Rex `hello.client.label` and
/// `herdr-core` peer ownership labels (used on iOS/Android where `hostname` is
/// unavailable or returns `"localhost"`). Call before `Backend::start`.
pub fn set_local_machine_label(label: impl Into<String>) {
    let cleaned = label
        .into()
        .trim()
        .trim_end_matches(".local")
        .to_string();
    if cleaned.is_empty() {
        return;
    }
    let lock = MACHINE_LABEL_OVERRIDE.get_or_init(|| std::sync::RwLock::new(None));
    if let Ok(mut guard) = lock.write() {
        *guard = Some(cleaned);
    }
}

/// Short human-readable hostname of this machine (cached once, strips `.local`), reported in
/// Rex `hello.client.label` and `herdr-core` peer ownership labels.
pub fn local_machine_label() -> String {
    if let Some(lock) = MACHINE_LABEL_OVERRIDE.get() {
        if let Ok(guard) = lock.read() {
            if let Some(ref custom) = *guard {
                if !custom.is_empty() {
                    return custom.clone();
                }
            }
        }
    }
    static LABEL: OnceLock<String> = OnceLock::new();
    LABEL
        .get_or_init(|| {
            let env_name = std::env::var("COMPUTERNAME")
                .ok()
                .or_else(|| std::env::var("HOSTNAME").ok())
                .filter(|s| {
                    let t = s.trim();
                    !t.is_empty() && !t.eq_ignore_ascii_case("localhost")
                });
            let raw = env_name.or_else(|| {
                if cfg!(any(target_os = "ios", target_os = "android")) {
                    return None;
                }
                let mut cmd = std::process::Command::new("hostname");
                #[cfg(target_os = "windows")]
                {
                    use std::os::windows::process::CommandExt;
                    cmd.creation_flags(0x0800_0000);
                }
                cmd.output()
                    .ok()
                    .filter(|o| o.status.success())
                    .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
                    .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("localhost"))
            });
            let cleaned = raw
                .unwrap_or_else(|| {
                    if cfg!(target_os = "macos") {
                        "Mac".into()
                    } else if cfg!(target_os = "ios") {
                        "iOS".into()
                    } else if cfg!(target_os = "android") {
                        "Android".into()
                    } else if cfg!(target_os = "windows") {
                        "Windows".into()
                    } else {
                        "Linux".into()
                    }
                })
                .trim()
                .trim_end_matches(".local")
                .to_string();
            cleaned
        })
        .clone()
}

fn local_platform_id() -> &'static str {
    if cfg!(target_os = "macos") {
        "macos"
    } else if cfg!(target_os = "ios") {
        "ios"
    } else if cfg!(target_os = "android") {
        "android"
    } else if cfg!(target_os = "windows") {
        "windows"
    } else {
        "linux"
    }
}

/// Human-readable peer identity for this Retty instance (e.g. `Retty (zfu-PC · Windows)`).
pub fn local_peer_summary() -> String {
    let os = if cfg!(target_os = "macos") {
        "macOS"
    } else if cfg!(target_os = "ios") {
        "iOS"
    } else if cfg!(target_os = "android") {
        "Android"
    } else if cfg!(target_os = "windows") {
        "Windows"
    } else {
        "Linux"
    };
    let host = local_machine_label();
    if host.eq_ignore_ascii_case(os) || host.is_empty() {
        format!("Retty ({os})")
    } else {
        format!("Retty ({host} · {os})")
    }
}

type PendingMap = Arc<Mutex<HashMap<String, oneshot::Sender<Result<Value>>>>>;

/// One live Rex `/api/control` WebSocket connection.
#[derive(Clone)]
pub struct ControlClient {
    tx: mpsc::UnboundedSender<Message>,
    pending: PendingMap,
    next_id: Arc<AtomicU64>,
    alive: Arc<AtomicBool>,
    pub welcome: Welcome,
}

impl ControlClient {
    pub async fn connect(
        base_url: &str,
        reconnect_token: Option<&str>,
    ) -> Result<(Self, mpsc::UnboundedReceiver<ControlEvent>, oneshot::Receiver<String>)> {
        Self::connect_with_revision(base_url, reconnect_token, API_REVISION).await
    }

    pub async fn connect_with_revision(
        base_url: &str,
        reconnect_token: Option<&str>,
        api_revision: u32,
    ) -> Result<(Self, mpsc::UnboundedReceiver<ControlEvent>, oneshot::Receiver<String>)> {
        let ws = connect_ws(base_url, "/api/control", CONTROL_PROTOCOL).await?;
        let (mut sink, mut stream) = ws.split();

        let hello_label = {
            let base = local_machine_label();
            // Rex Server currently normalizes unknown platforms (including `"android"`) to `"other"`,
            // so embed `· Android` in the client label on Android; `PeerClientInfo::display_summary`
            // suppresses `"other"` and deduplicates `"Android"` if a newer Rex Server preserves it.
            if cfg!(target_os = "android") && !base.to_ascii_lowercase().contains("android") {
                if base.is_empty() {
                    "Android".to_string()
                } else {
                    format!("{base} · Android")
                }
            } else {
                base
            }
        };

        let mut hello = json!({
            "type": "hello",
            "api_revision": api_revision,
            "api_min_revision": api_revision,
            "client": {
                "kind": "app",
                "platform": local_platform_id(),
                "name": "Retty",
                "version": env!("CARGO_PKG_VERSION"),
                "label": hello_label,
            }
        });
        if let Some(tok) = reconnect_token {
            hello["reconnect_token"] = Value::String(tok.to_string());
        }
        sink.send(Message::Text(hello.to_string().into())).await?;

        // Wait for welcome frame
        let welcome = timeout(Duration::from_secs(12), async {
            while let Some(msg) = stream.next().await {
                let msg = msg?;
                if let Message::Text(text) = msg {
                    if let Ok(v) = serde_json::from_str::<Value>(&text) {
                        if v.get("type").and_then(|t| t.as_str()) == Some("welcome") {
                            if v.get("protocol").and_then(|p| p.as_str()) != Some(CONTROL_PROTOCOL) {
                                return Err(anyhow!("unexpected control protocol"));
                            }
                            let c = v.get("client");
                            return Ok(Welcome {
                                client_id: c.and_then(|o| o.get("id")).and_then(|s| s.as_str()).map(String::from),
                                reconnect_token: c
                                    .and_then(|o| o.get("reconnect_token"))
                                    .and_then(|s| s.as_str())
                                    .map(String::from),
                                resumed: c.and_then(|o| o.get("resumed")).and_then(|b| b.as_bool()).unwrap_or(false),
                            });
                        }
                    }
                } else if let Message::Close(frame) = msg {
                    let reason = frame.map(|f| f.reason.to_string()).unwrap_or_default();
                    return Err(anyhow!(if reason.is_empty() { "closed before welcome".into() } else { reason }));
                }
            }
            Err(anyhow!("connection closed before welcome"))
        })
        .await
        .map_err(|_| anyhow!("timed out waiting for Rex welcome"))??;

        let (tx, mut rx) = mpsc::unbounded_channel::<Message>();
        let (ev_tx, ev_rx) = mpsc::unbounded_channel::<ControlEvent>();
        let (closed_tx, closed_rx) = oneshot::channel::<String>();
        let pending: PendingMap = Arc::new(Mutex::new(HashMap::new()));
        let alive = Arc::new(AtomicBool::new(true));

        // Writer + periodic ping task
        let alive_w = alive.clone();
        tokio::spawn(async move {
            let mut ping_interval = tokio::time::interval(Duration::from_secs(30));
            ping_interval.tick().await;
            loop {
                tokio::select! {
                    Some(msg) = rx.recv() => {
                        if sink.send(msg).await.is_err() {
                            break;
                        }
                    }
                    _ = ping_interval.tick() => {
                        if sink.send(Message::Ping(Vec::new().into())).await.is_err() {
                            break;
                        }
                    }
                    else => break,
                }
            }
            alive_w.store(false, Ordering::Relaxed);
            let _ = sink.close().await;
        });

        // Reader task
        let pending_r = pending.clone();
        let alive_r = alive.clone();
        let tx_pong = tx.clone();
        tokio::spawn(async move {
            let mut close_reason = String::from("connection closed");
            while let Some(item) = stream.next().await {
                match item {
                    Ok(Message::Text(text)) => {
                        if let Ok(v) = serde_json::from_str::<Value>(&text) {
                            match v.get("type").and_then(|t| t.as_str()) {
                                Some("response") => {
                                    if let Some(id) = v.get("id").and_then(|s| s.as_str()) {
                                        if let Some(waiter) = pending_r.lock().await.remove(id) {
                                            if let Some(err_val) = v.get("error").filter(|e| e.is_object()) {
                                                let body = serde_json::from_value::<RexErrorBody>(err_val.clone())
                                                    .unwrap_or_else(|_| RexErrorBody {
                                                        code: "error".into(),
                                                        message: err_val.to_string(),
                                                        status: 500,
                                                    });
                                                let _ = waiter.send(Err(anyhow!("{} ({})", body.message, body.code)));
                                            } else {
                                                let payload = v.get("payload").cloned().unwrap_or_else(|| json!({}));
                                                let _ = waiter.send(Ok(payload));
                                            }
                                        }
                                    }
                                }
                                Some("event") => {
                                    let seq = v.get("seq").and_then(|s| s.as_i64()).unwrap_or(0);
                                    if let Some(payload) = v.get("payload").cloned() {
                                        let _ = ev_tx.send(ControlEvent { seq, payload });
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                    Ok(Message::Ping(data)) => {
                        let _ = tx_pong.send(Message::Pong(data));
                    }
                    Ok(Message::Close(frame)) => {
                        if let Some(f) = frame {
                            if !f.reason.is_empty() {
                                close_reason = f.reason.to_string();
                            }
                        }
                        break;
                    }
                    Err(e) => {
                        close_reason = e.to_string();
                        break;
                    }
                    _ => {}
                }
            }
            alive_r.store(false, Ordering::Relaxed);
            let mut map = pending_r.lock().await;
            for (_, waiter) in map.drain() {
                let _ = waiter.send(Err(anyhow!("{close_reason}")));
            }
            let _ = closed_tx.send(close_reason);
        });

        Ok((
            Self {
                tx,
                pending,
                next_id: Arc::new(AtomicU64::new(1)),
                alive,
                welcome,
            },
            ev_rx,
            closed_rx,
        ))
    }

    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::Relaxed)
    }

    pub async fn call(&self, method: &str, payload: Option<Value>) -> Result<Value> {
        if !self.is_alive() {
            return Err(anyhow!("not connected"));
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed).to_string();
        let (tx, rx) = oneshot::channel();
        self.pending.lock().await.insert(id.clone(), tx);
        let mut req = json!({
            "type": "request",
            "id": id,
            "method": method,
        });
        if let Some(p) = payload {
            req["payload"] = p;
        }
        if self.tx.send(Message::Text(req.to_string().into())).is_err() {
            self.pending.lock().await.remove(&id);
            return Err(anyhow!("connection closed"));
        }
        match timeout(Duration::from_secs(15), rx).await {
            Ok(Ok(res)) => res,
            Ok(Err(_)) => Err(anyhow!("connection closed")),
            Err(_) => {
                self.pending.lock().await.remove(&id);
                Err(anyhow!("{method}: timed out"))
            }
        }
    }

    pub async fn call_as<T: DeserializeOwned>(&self, method: &str, payload: Option<Value>) -> Result<T> {
        let val = self.call(method, payload).await?;
        Ok(serde_json::from_value(val)?)
    }

    /// Pipelined fire-and-forget RPC over the single FIFO-ordered `/api/control` WebSocket.
    /// Preserves strict FIFO ordering for interactive keystrokes, mouse wheel ticks, and
    /// `own_block` -> `resize` -> `set_theme` sequences without blocking subsequent input
    /// behind a full network round-trip ACK.
    pub fn call_no_wait(&self, method: &str, payload: Option<Value>) -> bool {
        if !self.is_alive() {
            return false;
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed).to_string();
        let mut req = json!({
            "type": "request",
            "id": id,
            "method": method,
        });
        if let Some(p) = payload {
            req["payload"] = p;
        }
        self.tx.send(Message::Text(req.to_string().into())).is_ok()
    }

    pub fn close(&self) {
        self.alive.store(false, Ordering::Relaxed);
        let _ = self.tx.send(Message::Close(None));
    }
}
