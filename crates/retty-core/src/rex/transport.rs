use anyhow::{anyhow, Context, Result};
use futures_util::{Sink, Stream};
use http::Request;
use std::path::PathBuf;
use std::pin::Pin;
use std::process::Stdio;
use std::task::{Context as TaskContext, Poll};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio_tungstenite::tungstenite::Message;

/// Type-erased bidirectional WebSocket stream over any transport (Unix socket, TLS/TCP, or SSH stdio).
pub type RexWebSocket = Pin<Box<dyn RexWsTrait>>;

pub trait RexWsTrait:
    Stream<Item = Result<Message, tokio_tungstenite::tungstenite::Error>>
    + Sink<Message, Error = tokio_tungstenite::tungstenite::Error>
    + Send
    + Unpin
{
}

impl<T> RexWsTrait for T where
    T: Stream<Item = Result<Message, tokio_tungstenite::tungstenite::Error>>
        + Sink<Message, Error = tokio_tungstenite::tungstenite::Error>
        + Send
        + Unpin
{
}

/// AsyncRead + AsyncWrite wrapper over a spawned child process's stdin/stdout (used for SSH
/// `rex __internal dial-stdio` and Windows local `rex __internal dial-stdio`).
struct ChildStdioStream {
    _child: Child,
    stdout: ChildStdout,
    stdin: ChildStdin,
}

impl AsyncRead for ChildStdioStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.stdout).poll_read(cx, buf)
    }
}

impl AsyncWrite for ChildStdioStream {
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

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.stdin).poll_shutdown(cx)
    }
}

/// Open a WebSocket to a Rex endpoint (`local://`, `unix:///...`, `https://...`, `http://...`, or `ssh://...`)
/// for either `/api/control` (`rex.control.v1`) or `/api/data` (`rex.data.terminal.v1`).
pub async fn connect_ws(base_url: &str, path: &str, subprotocol: &str) -> Result<RexWebSocket> {
    if base_url.starts_with("local://") {
        return connect_local_ws(path, subprotocol).await;
    }
    if let Some(sock_path) = base_url.strip_prefix("unix://") {
        return connect_unix_ws(sock_path, path, subprotocol).await;
    }
    if let Some(ssh_target) = base_url.strip_prefix("ssh://") {
        return connect_ssh_ws(ssh_target, path, subprotocol).await;
    }
    connect_http_ws(base_url, path, subprotocol).await
}

fn unlimited_ws_config() -> tokio_tungstenite::tungstenite::protocol::WebSocketConfig {
    tokio_tungstenite::tungstenite::protocol::WebSocketConfig::default()
        .max_message_size(None)
        .max_frame_size(None)
}

fn ws_request(ws_url: &str, host_header: &str, subprotocol: &str) -> Result<Request<()>> {
    use tokio_tungstenite::tungstenite::handshake::client::generate_key;
    Ok(Request::builder()
        .method("GET")
        .uri(ws_url)
        .header("Host", host_header)
        .header("Connection", "Upgrade")
        .header("Upgrade", "websocket")
        .header("Sec-WebSocket-Version", "13")
        .header("Sec-WebSocket-Key", generate_key())
        .header("Sec-WebSocket-Protocol", subprotocol)
        .body(())?)
}

async fn connect_http_ws(base_url: &str, path: &str, subprotocol: &str) -> Result<RexWebSocket> {
    let ws_base = if let Some(rest) = base_url.strip_prefix("https://") {
        format!("wss://{rest}")
    } else if let Some(rest) = base_url.strip_prefix("http://") {
        format!("ws://{rest}")
    } else {
        base_url.to_string()
    };
    let full = format!("{}{}", ws_base.trim_end_matches('/'), path);
    let parsed = url::Url::parse(&full)?;
    let host_header = match (parsed.host_str(), parsed.port()) {
        (Some(h), Some(p)) => format!("{h}:{p}"),
        (Some(h), None) => h.to_string(),
        _ => "localhost".to_string(),
    };
    let req = ws_request(&full, &host_header, subprotocol)?;
    let (ws, _resp) = tokio_tungstenite::connect_async_with_config(req, Some(unlimited_ws_config()), false)
        .await
        .with_context(|| format!("connecting to {full}"))?;
    Ok(Box::pin(ws))
}

#[cfg(unix)]
async fn connect_unix_ws(raw_path: &str, path: &str, subprotocol: &str) -> Result<RexWebSocket> {
    let decoded = percent_decode_path(raw_path);
    let stream = tokio::net::UnixStream::connect(&decoded)
        .await
        .with_context(|| format!("connecting to Unix socket {decoded}"))?;
    let req = ws_request(&format!("ws://localhost{path}"), "localhost", subprotocol)?;
    let (ws, _resp) = tokio_tungstenite::client_async_with_config(req, stream, Some(unlimited_ws_config()))
        .await
        .with_context(|| format!("WebSocket handshake over {decoded}"))?;
    Ok(Box::pin(ws))
}

#[cfg(not(unix))]
async fn connect_unix_ws(_raw_path: &str, _path: &str, _subprotocol: &str) -> Result<RexWebSocket> {
    Err(anyhow!("unix:// sockets are only supported on macOS and Linux"))
}

async fn connect_local_ws(path: &str, subprotocol: &str) -> Result<RexWebSocket> {
    #[cfg(unix)]
    {
        if let Some(sock) = discover_local_rex_socket() {
            if let Ok(ws) = connect_unix_ws(&sock.to_string_lossy(), path, subprotocol).await {
                return Ok(ws);
            }
        }
    }
    // Fallback on Windows (named pipe) or when local Unix socket needs autostart: run `rex __internal dial-stdio`.
    connect_local_stdio_ws(path, subprotocol).await
}

#[cfg(unix)]
pub fn discover_local_rex_socket() -> Option<PathBuf> {
    if let Ok(custom) = std::env::var("REX_SERVER") {
        if let Some(p) = custom.strip_prefix("unix://") {
            let pb = PathBuf::from(percent_decode_path(p));
            if pb.exists() {
                return Some(pb);
            }
        }
    }
    if let Some(home) = dirs::home_dir() {
        let mac = home.join("Library/Application Support/rex/server.sock");
        if mac.exists() {
            return Some(mac);
        }
    }
    if let Ok(xdg) = std::env::var("XDG_RUNTIME_DIR") {
        let linux = PathBuf::from(xdg).join("rex/server.sock");
        if linux.exists() {
            return Some(linux);
        }
    }
    None
}

async fn connect_local_stdio_ws(path: &str, subprotocol: &str) -> Result<RexWebSocket> {
    let rex_bin = find_local_rex_binary().unwrap_or_else(|| PathBuf::from("rex"));
    let mut cmd = Command::new(rex_bin);
    cmd.args(["__internal", "dial-stdio"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = cmd.spawn().context("spawning local `rex __internal dial-stdio`")?;
    let stdin = child.stdin.take().ok_or_else(|| anyhow!("missing child stdin"))?;
    let stdout = child.stdout.take().ok_or_else(|| anyhow!("missing child stdout"))?;
    let stream = ChildStdioStream { _child: child, stdout, stdin };
    let req = ws_request(&format!("ws://localhost{path}"), "localhost", subprotocol)?;
    let (ws, _) = tokio_tungstenite::client_async_with_config(req, stream, Some(unlimited_ws_config()))
        .await
        .context("WebSocket handshake over local rex dial-stdio")?;
    Ok(Box::pin(ws))
}

fn find_local_rex_binary() -> Option<PathBuf> {
    if let Some(home) = dirs::home_dir() {
        let mac = home.join(
            "Library/Application Support/com.superlogical.rex/RexServer/Versions/Current/Rex Server.app/Contents/MacOS/rex",
        );
        if mac.exists() {
            return Some(mac);
        }
        let local_bin = home.join(".local/bin/rex");
        if local_bin.exists() {
            return Some(local_bin);
        }
    }
    #[cfg(target_os = "windows")]
    if let Some(local_app) = dirs::data_local_dir() {
        for rel in [
            "Superlogical\\Rex\\bin\\rex-server.exe",
            "Superlogical\\Rex\\rex.com",
            "Superlogical\\Rex\\rex.exe",
            "Programs\\Rex\\bin\\rex-server.exe",
            "Programs\\Rex\\rex.exe",
        ] {
            let p = local_app.join(rel);
            if p.exists() {
                return Some(p);
            }
        }
    }
    None
}

const REMOTE_DIAL_STDIO_CMD: &str = concat!(
    "sh -c 'export PATH=\"$PATH:$HOME/.local/bin:/opt/homebrew/bin:/usr/local/bin:/usr/bin:",
    "/nix/var/nix/profiles/default/bin:",
    "$HOME/Library/Application Support/com.superlogical.rex/RexServer/Versions/Current/Rex Server.app/Contents/MacOS\"; ",
    "if command -v rex >/dev/null 2>&1; then exec rex __internal dial-stdio; fi; ",
    "echo \"rex was not found on this machine\" >&2; exit 127'"
);

/// Connect to a remote Rex server over SSH.
/// On mobile (`mobile-ssh` feature), uses in-process `russh`; on desktop, uses OpenSSH (`ssh`).
async fn connect_ssh_ws(ssh_authority_raw: &str, path: &str, subprotocol: &str) -> Result<RexWebSocket> {
    #[cfg(feature = "mobile-ssh")]
    {
        let stream = crate::ssh_russh::exec_stream(ssh_authority_raw, REMOTE_DIAL_STDIO_CMD).await?;
        let req = ws_request(&format!("ws://127.0.0.1:7297{path}"), "127.0.0.1:7297", subprotocol)?;
        let (ws, _) = tokio_tungstenite::client_async_with_config(req, stream, Some(unlimited_ws_config()))
            .await
            .map_err(|err| anyhow!("SSH ssh://{ssh_authority_raw}: {err}"))?;
        return Ok(Box::pin(ws));
    }

    #[cfg(not(feature = "mobile-ssh"))]
    {
        let (ssh_authority, jump_host) = crate::config::split_ssh_authority_and_jump(ssh_authority_raw);
    let target = format!("ssh://{ssh_authority}");
    let mut cmd = Command::new("ssh");
    cmd.args([
        "-T",
        "-o",
        "ClearAllForwardings=yes",
        "-o",
        "ForwardAgent=no",
        "-o",
        "ServerAliveInterval=15",
        "-o",
        "ServerAliveCountMax=3",
        "-o",
        "ConnectTimeout=10",
    ]);
    crate::ssh::configure_ssh_auth(&mut cmd, ssh_authority_raw);
    if let Some(jump) = jump_host {
        let norm_jump = crate::config::normalize_jump_host(jump)
            .map_err(|e| anyhow!(e))?;
        if let Some(j) = norm_jump {
            cmd.arg("-J").arg(j);
        }
    }
    #[cfg(unix)]
    {
        if let Some(ctl) = ssh_control_path(ssh_authority_raw) {
            cmd.args([
                "-o",
                "ControlMaster=auto",
                "-o",
                &format!("ControlPath={}", ctl.display()),
                "-o",
                "ControlPersist=60",
            ]);
        }
    }
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd.arg("--")
        .arg(&target)
        .arg(REMOTE_DIAL_STDIO_CMD)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    let mut child = cmd
        .spawn()
        .with_context(|| format!("spawning ssh to {target}"))?;
    let stdin = child.stdin.take().ok_or_else(|| anyhow!("missing ssh stdin"))?;
    let stdout = child.stdout.take().ok_or_else(|| anyhow!("missing ssh stdout"))?;
    let mut stderr = child.stderr.take();
    let stream = ChildStdioStream { _child: child, stdout, stdin };
    let req = ws_request(&format!("ws://127.0.0.1:7297{path}"), "127.0.0.1:7297", subprotocol)?;
    match tokio_tungstenite::client_async_with_config(req, stream, Some(unlimited_ws_config())).await {
        Ok((ws, _)) => Ok(Box::pin(ws)),
        Err(err) => {
            let err_text = crate::ssh::read_ssh_stderr_log(stderr.take()).await;
            if !err_text.is_empty() {
                Err(anyhow!("SSH {target}:\n{err_text}"))
            } else {
                Err(anyhow!("SSH {target}: {err}"))
            }
        }
    }
    }
}

#[cfg(unix)]
pub(crate) fn ssh_control_path(authority: &str) -> Option<PathBuf> {
    let dir = dirs::cache_dir().unwrap_or_else(std::env::temp_dir).join("retty-ssh");
    let _ = std::fs::create_dir_all(&dir);
    // Keep socket path short (macOS sun_path max is 104 bytes) by hashing authority.
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    authority.hash(&mut hasher);
    Some(dir.join(format!("c-{:016x}", hasher.finish())))
}

#[cfg(unix)]
fn percent_decode_path(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(unix)]
fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}
