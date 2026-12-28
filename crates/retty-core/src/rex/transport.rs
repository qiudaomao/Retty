use anyhow::{anyhow, Context, Result};
use futures_util::{Sink, Stream};
use http::Request;
use std::collections::HashMap;
use std::path::PathBuf;
use std::pin::Pin;
use std::process::Stdio;
use std::sync::{Mutex, OnceLock};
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
    _tracked: crate::ssh::TrackedChildPid,
    _child: Child,
    stdout: ChildStdout,
    stdin: ChildStdin,
}

impl ChildStdioStream {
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

/// Ensure `rustls` has a process-wide default `CryptoProvider` (`ring`) installed before any
/// `wss://` / `https://` TLS handshake. Without this, `rustls 0.23`'s `ClientConfig::builder()`
/// panics inside `tokio-tungstenite` when no crypto provider has been registered yet.
#[allow(deprecated)]
pub fn ensure_rustls_crypto_provider() {
    static INIT: std::sync::Once = std::sync::Once::new();
    INIT.call_once(|| {
        if rustls::crypto::CryptoProvider::get_default().is_none() {
            let _ = rustls::crypto::ring::default_provider().install_default();
        }
    });
}

async fn connect_http_ws(base_url: &str, path: &str, subprotocol: &str) -> Result<RexWebSocket> {
    let ws_base = if let Some(rest) = base_url.strip_prefix("https://") {
        format!("wss://{rest}")
    } else if let Some(rest) = base_url.strip_prefix("http://") {
        format!("ws://{rest}")
    } else {
        base_url.to_string()
    };
    if ws_base.starts_with("wss://") {
        ensure_rustls_crypto_provider();
    }
    let full = format!("{}{}", ws_base.trim_end_matches('/'), path);
    let parsed = url::Url::parse(&full)?;
    let host_header = match (parsed.host_str(), parsed.port()) {
        (Some(h), Some(p)) => format!("{h}:{p}"),
        (Some(h), None) => h.to_string(),
        _ => "localhost".to_string(),
    };
    let req = ws_request(&full, &host_header, subprotocol)?;
    let (ws, _resp) = tokio_tungstenite::connect_async_with_config(req, Some(unlimited_ws_config()), true)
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
    let mut child = cmd.spawn().map_err(|err| {
        if err.kind() == std::io::ErrorKind::NotFound {
            anyhow!("rex was not found on this machine (local)")
        } else {
            anyhow!(err).context("spawning local `rex __internal dial-stdio`")
        }
    })?;
    let stdin = child.stdin.take().ok_or_else(|| anyhow!("missing child stdin"))?;
    let stdout = child.stdout.take().ok_or_else(|| anyhow!("missing child stdout"))?;
    let stream = ChildStdioStream::new(child, stdout, stdin);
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
            "Superlogical\\Rex\\bin\\rex.exe",
            "Superlogical\\Rex\\bin\\rex-server.exe",
            "Superlogical\\Rex\\rex.com",
            "Superlogical\\Rex\\rex.exe",
            "Programs\\Rex\\bin\\rex.exe",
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

const REMOTE_DIAL_STDIO_CMD_UNIX: &str = concat!(
    "sh -c 'export PATH=\"$PATH:$HOME/.local/bin:/opt/homebrew/bin:/usr/local/bin:/usr/bin:",
    "/nix/var/nix/profiles/default/bin:",
    "$HOME/Library/Application Support/com.superlogical.rex/RexServer/Versions/Current/Rex Server.app/Contents/MacOS\"; ",
    "if command -v rex >/dev/null 2>&1; then exec rex __internal dial-stdio; fi; ",
    "echo \"rex was not found on this machine\" >&2; exit 127'"
);

/// Direct invocation that works on Windows (`cmd.exe` and PowerShell) as well as Unix whenever
/// `rex` / `rex.exe` is already on `PATH`.
const REMOTE_DIAL_STDIO_CMD_DIRECT: &str = "rex __internal dial-stdio";

/// Windows `cmd.exe` fallback when `rex.exe` is installed in `%LOCALAPPDATA%` but missing from `PATH`.
const REMOTE_DIAL_STDIO_CMD_WIN_CMD: &str =
    "\"%LOCALAPPDATA%\\Superlogical\\Rex\\bin\\rex.exe\" __internal dial-stdio";

/// Windows PowerShell fallback when OpenSSH's DefaultShell is PowerShell and `rex.exe` is not on `PATH`.
const REMOTE_DIAL_STDIO_CMD_WIN_PS: &str =
    "& \"$env:LOCALAPPDATA\\Superlogical\\Rex\\bin\\rex.exe\" __internal dial-stdio";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SshDialDialect {
    UnixSh,
    DirectRex,
    WindowsCmdLocalAppData,
    WindowsPsLocalAppData,
}

impl SshDialDialect {
    const ALL: [Self; 4] = [
        Self::UnixSh,
        Self::DirectRex,
        Self::WindowsCmdLocalAppData,
        Self::WindowsPsLocalAppData,
    ];

    fn command(self) -> &'static str {
        match self {
            Self::UnixSh => REMOTE_DIAL_STDIO_CMD_UNIX,
            Self::DirectRex => REMOTE_DIAL_STDIO_CMD_DIRECT,
            Self::WindowsCmdLocalAppData => REMOTE_DIAL_STDIO_CMD_WIN_CMD,
            Self::WindowsPsLocalAppData => REMOTE_DIAL_STDIO_CMD_WIN_PS,
        }
    }
}

fn ssh_dialect_cache() -> &'static Mutex<HashMap<String, SshDialDialect>> {
    static CACHE: OnceLock<Mutex<HashMap<String, SshDialDialect>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn dialect_cache_key(ssh_authority_raw: &str) -> String {
    ssh_authority_raw.trim().to_ascii_lowercase()
}

fn ordered_ssh_dialects(ssh_authority_raw: &str) -> Vec<SshDialDialect> {
    let cached = ssh_dialect_cache()
        .lock()
        .ok()
        .and_then(|m| m.get(&dialect_cache_key(ssh_authority_raw)).copied());
    let mut order = Vec::with_capacity(SshDialDialect::ALL.len());
    if let Some(d) = cached {
        order.push(d);
    }
    for d in SshDialDialect::ALL {
        if !order.contains(&d) {
            order.push(d);
        }
    }
    order
}

fn remember_ssh_dialect(ssh_authority_raw: &str, dialect: SshDialDialect) {
    if let Ok(mut m) = ssh_dialect_cache().lock() {
        m.insert(dialect_cache_key(ssh_authority_raw), dialect);
    }
}

/// Returns `true` when remote Unix `sh` explicitly confirmed `rex` is not installed.
/// Unlike `'sh' is not recognized` (Windows shell mismatch), retrying Windows dialects on a Unix
/// host will only produce shell syntax errors (e.g. `bash: syntax error near unexpected token '&'`).
fn is_rex_not_found_stderr(stderr_text: &str) -> bool {
    let low = stderr_text.to_ascii_lowercase();
    low.contains("rex was not found on this machine")
}

/// Returns `true` when remote stderr looks like a missing executable / missing path error across
/// Unix, Windows `cmd.exe`, or PowerShell.
fn is_missing_command_stderr(stderr_text: &str) -> bool {
    let low = stderr_text.to_ascii_lowercase();
    [
        "rex was not found on this machine",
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

/// Returns `true` when an SSH stderr log clearly indicates a transport or authentication failure
/// (so retrying alternate remote shell dialects cannot succeed).
fn is_ssh_transport_or_auth_error(stderr_text: &str) -> bool {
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

/// Returns `true` when a WebSocket handshake error over SSH stdio is consistent with a remote shell
/// dialect mismatch (for example, Windows `cmd.exe` printing `'sh' is not recognized...` to stdout,
/// causing `httparse error: invalid HTTP version`, or exiting immediately with EOF).
fn is_retryable_dialect_ws_error(err: &tokio_tungstenite::tungstenite::Error) -> bool {
    use tokio_tungstenite::tungstenite::Error as WsErr;
    matches!(err, WsErr::Protocol(_) | WsErr::HttpFormat(_) | WsErr::Io(_))
}

/// Connect to a remote Rex server over SSH.
/// On mobile (`mobile-ssh` feature), uses in-process `russh`; on desktop, uses OpenSSH (`ssh`).
/// Automatically falls back from Unix `sh -c` to Windows-compatible `rex __internal dial-stdio`
/// commands when targeting Windows OpenSSH hosts (`cmd.exe` or PowerShell).
async fn connect_ssh_ws(ssh_authority_raw: &str, path: &str, subprotocol: &str) -> Result<RexWebSocket> {
    let dialects = ordered_ssh_dialects(ssh_authority_raw);
    let mut last_err: Option<anyhow::Error> = None;
    let mut saw_missing_command = false;

    for (idx, dialect) in dialects.iter().copied().enumerate() {
        let has_next = idx + 1 < dialects.len();
        match connect_ssh_ws_with_cmd(ssh_authority_raw, path, subprotocol, dialect.command()).await {
            Ok(ws) => {
                remember_ssh_dialect(ssh_authority_raw, dialect);
                return Ok(ws);
            }
            Err((err, retryable)) => {
                let err_str = format!("{err:#}");
                if is_missing_command_stderr(&err_str) {
                    saw_missing_command = true;
                }
                if has_next && retryable {
                    log::debug!(
                        "SSH dial dialect {:?} failed for {} ({err:#}); trying next dialect",
                        dialect,
                        ssh_authority_raw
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
            "SSH ssh://{ssh_authority_raw}: rex was not found on this machine"
        ));
    }
    Err(last_err.unwrap_or_else(|| anyhow!("SSH ssh://{ssh_authority_raw}: connection failed")))
}

async fn connect_ssh_ws_with_cmd(
    ssh_authority_raw: &str,
    path: &str,
    subprotocol: &str,
    remote_cmd: &str,
) -> std::result::Result<RexWebSocket, (anyhow::Error, bool)> {
    #[cfg(feature = "mobile-ssh")]
    {
        let (stream, stderr_buf) = crate::ssh_russh::exec_stream_with_stderr(ssh_authority_raw, remote_cmd)
            .await
            .map_err(|e| (e, false))?;
        let req = ws_request(&format!("ws://127.0.0.1:7297{path}"), "127.0.0.1:7297", subprotocol)
            .map_err(|e| (e, false))?;
        match tokio_tungstenite::client_async_with_config(req, stream, Some(unlimited_ws_config())).await {
            Ok((ws, _)) => return Ok(Box::pin(ws)),
            Err(err) => {
                let err_text = crate::ssh_russh::read_russh_stderr_log(&stderr_buf).await;
                if is_rex_not_found_stderr(&err_text) {
                    return Err((
                        anyhow!("SSH ssh://{ssh_authority_raw}: rex was not found on this machine"),
                        false,
                    ));
                }
                let retryable = is_retryable_dialect_ws_error(&err)
                    && !is_ssh_transport_or_auth_error(&err_text);
                if !err_text.is_empty() {
                    return Err((anyhow!("SSH ssh://{ssh_authority_raw}:\n{err_text}"), retryable));
                }
                return Err((anyhow!("SSH ssh://{ssh_authority_raw}: {err}"), retryable));
            }
        }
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
            "-o",
            "IPQoS=none",
        ]);
        crate::ssh::configure_ssh_auth(&mut cmd, ssh_authority_raw);
        if let Some(jump) = jump_host {
            let norm_jump = crate::config::normalize_jump_host(jump)
                .map_err(|e| (anyhow!(e), false))?;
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
            .arg(remote_cmd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        let mut child = cmd
            .spawn()
            .with_context(|| format!("spawning ssh to {target}"))
            .map_err(|e| (e, false))?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| (anyhow!("missing ssh stdin"), false))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| (anyhow!("missing ssh stdout"), false))?;
        let mut stderr = child.stderr.take();
        let stream = ChildStdioStream::new(child, stdout, stdin);
        let req = ws_request(&format!("ws://127.0.0.1:7297{path}"), "127.0.0.1:7297", subprotocol)
            .map_err(|e| (e, false))?;
        match tokio_tungstenite::client_async_with_config(req, stream, Some(unlimited_ws_config())).await {
            Ok((ws, _)) => Ok(Box::pin(ws)),
            Err(err) => {
                let err_text = crate::ssh::read_ssh_stderr_log(stderr.take()).await;
                if is_rex_not_found_stderr(&err_text) {
                    return Err((
                        anyhow!("SSH {target}: rex was not found on this machine"),
                        false,
                    ));
                }
                let retryable = is_retryable_dialect_ws_error(&err)
                    && !is_ssh_transport_or_auth_error(&err_text);
                if !err_text.is_empty() {
                    Err((anyhow!("SSH {target}:\n{err_text}"), retryable))
                } else {
                    Err((anyhow!("SSH {target}: {err}"), retryable))
                }
            }
        }
    }
}

#[cfg(unix)]
pub(crate) fn ssh_control_path(authority: &str) -> Option<PathBuf> {
    crate::ssh::ssh_control_path_for("c", authority)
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

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncWriteExt;

    #[tokio::test]
    async fn windows_cmd_sh_missing_error_is_retryable() {
        let (client_io, mut server_io) = tokio::io::duplex(4096);
        tokio::spawn(async move {
            let _ = server_io
                .write_all(
                    b"'sh' is not recognized as an internal or external command,\r\noperable program or batch file.\r\n",
                )
                .await;
            let _ = server_io.shutdown().await;
        });

        let req = ws_request("ws://127.0.0.1:7297/api/control", "127.0.0.1:7297", "rex.control.v1")
            .unwrap();
        let err = tokio_tungstenite::client_async_with_config(req, client_io, Some(unlimited_ws_config()))
            .await
            .err()
            .expect("expected handshake error");
        assert!(
            is_retryable_dialect_ws_error(&err),
            "expected retryable dialect error, got: {err:?}"
        );
    }

    #[tokio::test]
    async fn immediate_eof_error_is_retryable() {
        let (client_io, mut server_io) = tokio::io::duplex(64);
        tokio::spawn(async move {
            let _ = server_io.shutdown().await;
        });

        let req = ws_request("ws://127.0.0.1:7297/api/control", "127.0.0.1:7297", "rex.control.v1")
            .unwrap();
        let err = tokio_tungstenite::client_async_with_config(req, client_io, Some(unlimited_ws_config()))
            .await
            .err()
            .expect("expected EOF error");
        assert!(
            is_retryable_dialect_ws_error(&err),
            "expected retryable EOF error, got: {err:?}"
        );
    }

    #[test]
    fn ssh_auth_errors_are_not_retried_across_dialects() {
        assert!(is_ssh_transport_or_auth_error(
            "zfu@192.168.23.4: Permission denied (publickey,password)."
        ));
        assert!(is_ssh_transport_or_auth_error(
            "ssh: connect to host 192.168.23.4 port 22: Connection refused"
        ));
        assert!(!is_ssh_transport_or_auth_error(""));
        assert!(!is_ssh_transport_or_auth_error(
            "'sh' is not recognized as an internal or external command"
        ));
        assert!(!is_ssh_transport_or_auth_error(
            "rex was not found on this machine"
        ));
    }

    #[test]
    fn rex_not_found_stderr_stops_dialect_retry_and_detects_windows_missing() {
        assert!(is_rex_not_found_stderr("rex was not found on this machine"));
        assert!(is_rex_not_found_stderr("SSH ssh://hk:\nrex was not found on this machine"));
        assert!(!is_rex_not_found_stderr(
            "'sh' is not recognized as an internal or external command"
        ));
        assert!(is_missing_command_stderr(
            "'rex' is not recognized as an internal or external command"
        ));
        assert!(is_missing_command_stderr(
            "The system cannot find the path specified."
        ));
        assert!(!is_missing_command_stderr("Permission denied (publickey)."));
    }

    #[test]
    fn dialect_cache_prioritizes_last_working_dialect() {
        let host = "test-win-cache-host@192.0.2.99";
        assert_eq!(ordered_ssh_dialects(host)[0], SshDialDialect::UnixSh);
        remember_ssh_dialect(host, SshDialDialect::DirectRex);
        let order = ordered_ssh_dialects(host);
        assert_eq!(order[0], SshDialDialect::DirectRex);
        assert_eq!(order.len(), SshDialDialect::ALL.len());
    }

    #[test]
    #[allow(deprecated)]
    fn rustls_default_crypto_provider_installs_cleanly() {
        ensure_rustls_crypto_provider();
        assert!(
            rustls::crypto::CryptoProvider::get_default().is_some(),
            "expected default rustls CryptoProvider to be installed"
        );
        let roots = rustls::RootCertStore::empty();
        let _cfg = rustls::ClientConfig::builder()
            .with_root_certificates(roots)
            .with_no_client_auth();
    }

    #[tokio::test]
    #[ignore]
    async fn live_https_connect_ws_smoke() {
        let url = std::env::var("RETTY_TEST_HTTPS_URL")
            .expect("set RETTY_TEST_HTTPS_URL=https://host.tailnet.ts.net");
        let _ws = connect_ws(&url, "/api/control", "rex.control.v1")
            .await
            .expect("https/wss connect_ws failed");
        let (client, _rx, _closed) = crate::rex::control::ControlClient::connect(&url, None)
            .await
            .expect("ControlClient::connect over https failed");
        println!(
            "Connected to {url}: client_id={:?} resumed={}",
            client.welcome.client_id,
            client.welcome.resumed
        );
        drop(client);
    }

    #[tokio::test]
    #[ignore]
    async fn live_ssh_connect_ws_smoke() {
        let url = std::env::var("RETTY_TEST_SSH_URL").expect("set RETTY_TEST_SSH_URL=ssh://user@host");
        let auth = url.strip_prefix("ssh://").expect("must start with ssh://");
        let _ws1 = connect_ws(&url, "/api/control", "rex.control.v1")
            .await
            .expect("first connect_ws failed");
        let cached = ordered_ssh_dialects(auth)[0];
        println!("Connected to {url} using dialect: {cached:?}");
        let _ws2 = connect_ws(&url, "/api/control", "rex.control.v1")
            .await
            .expect("second (cached) connect_ws failed");
    }
}
