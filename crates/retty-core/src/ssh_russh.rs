//! In-process pure-Rust SSH transport powered by `russh` for mobile (Android/iOS) platforms
//! where spawning OpenSSH subprocesses is forbidden or unavailable.
//!
//! Features:
//! - Persistent connection pooling per canonical SSH target (multiplexing control WS, terminal
//!   data streams, and one-shot commands over a single TCP/SSH session, akin to OpenSSH ControlMaster).
//! - Multi-hop `ProxyJump` via `direct-tcpip` channel chaining.
//! - Private key (Ed25519/RSA/ECDSA OpenSSH/PEM), password, and keyboard-interactive auth.

#![cfg(feature = "mobile-ssh")]

use anyhow::{anyhow, Context, Result};
use russh::client::{self, AuthResult, Handle, Handler, KeyboardInteractiveAuthResponse};
use russh::keys::{
    decode_secret_key, HashAlg, PrivateKeyWithHashAlg, PublicKey, PublicKeyOrCertificate,
};
use std::path::PathBuf;
use std::sync::LazyLock;
use russh::{ChannelMsg, Disconnect};
use std::collections::HashMap;
use std::pin::Pin;
use std::sync::{Arc, OnceLock};
use std::task::{Context as TaskContext, Poll};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, DuplexStream, ReadBuf};
use tokio::sync::{Mutex, Semaphore};

/// Bidirectional `AsyncRead + AsyncWrite` stream bridged to a `russh` exec `Channel` via
/// `tokio::io::duplex`, avoiding `russh::ChannelStream` `poll_read`/`poll_write` quirks.
pub struct RusshExecStream {
    stream: DuplexStream,
}

impl AsyncRead for RusshExecStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.stream).poll_read(cx, buf)
    }
}

impl AsyncWrite for RusshExecStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut self.stream).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.stream).poll_flush(cx)
    }

    fn poll_shutdown(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
    ) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.stream).poll_shutdown(cx)
    }
}

/// russh [`Handler`] enforcing trust-on-first-use (TOFU) server host-key verification per
/// `host:port`, mirroring OpenSSH's `StrictHostKeyChecking=accept-new` semantics.
///
/// Keys are matched against a standard `known_hosts`-format file (default:
/// `<config_dir>/retty/known_hosts`, overridable via [`set_known_hosts_path`] for mobile
/// app sandboxes that have no platform config dir) plus an in-process first-use cache.
/// An unknown key is trusted and recorded on first use; a *changed* key for a known host
/// aborts the connection.
pub struct RettySshHandler {
    host: String,
    port: u16,
}

impl RettySshHandler {
    pub fn new(host: &str, port: u16) -> Self {
        Self {
            host: host.to_string(),
            port,
        }
    }
}

/// In-process first-use cache: `"host:port"` -> OpenSSH-format key line.
static KNOWN_HOSTS_MEM: LazyLock<std::sync::Mutex<HashMap<String, String>>> =
    LazyLock::new(|| std::sync::Mutex::new(HashMap::new()));

/// Optional `known_hosts` file path override (e.g. a mobile app's private data dir).
static KNOWN_HOSTS_PATH: LazyLock<std::sync::Mutex<Option<PathBuf>>> =
    LazyLock::new(|| std::sync::Mutex::new(None));

/// Point TOFU host-key persistence at an app-managed file. Mobile sandboxes (Android/iOS)
/// have no `dirs::config_dir()`, so the FFI layer sets this to the app's data dir on startup;
/// `None` restores the default `<config_dir>/retty/known_hosts`.
pub fn set_known_hosts_path(path: Option<PathBuf>) {
    if let Ok(mut guard) = KNOWN_HOSTS_PATH.lock() {
        *guard = path;
    }
}

fn known_hosts_path() -> Option<PathBuf> {
    KNOWN_HOSTS_PATH
        .lock()
        .ok()
        .and_then(|p| p.clone())
        .or_else(|| dirs::config_dir().map(|d| d.join("retty").join("known_hosts")))
}

/// Append a trusted host key to the `known_hosts` file in standard OpenSSH format
/// (`[host]:port keytype base64`, bare `host` for the default port).
fn append_known_host(path: &std::path::Path, host: &str, port: u16, key_line: &str) -> Result<()> {
    use std::fs::OpenOptions;
    use std::io::Write;

    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let host_field = if port == 22 {
        host.to_string()
    } else {
        format!("[{host}]:{port}")
    };
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    writeln!(file, "{host_field} {key_line}")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

/// Trust-on-first-use check for a server host key: accept and record on first sight,
/// accept an exact match, and refuse a *changed* key for a known host.
fn verify_or_trust_server_key(host: &str, port: u16, server_key: &PublicKey) -> Result<bool> {
    let mem_key = format!("{host}:{port}");
    let key_line = server_key
        .to_openssh()
        .map_err(|e| anyhow!("encoding SSH host key: {e}"))?;
    let fingerprint = server_key.fingerprint(HashAlg::Sha256).to_string();

    // 1. Trusted earlier in this process (also covers file-less sandboxed runs).
    if let Ok(mem) = KNOWN_HOSTS_MEM.lock() {
        if let Some(known) = mem.get(&mem_key) {
            if known == &key_line {
                return Ok(true);
            }
            return Err(anyhow!(
                "SSH host key for {host}:{port} changed since it was trusted in this session \
                 (got {fingerprint})"
            ));
        }
    }

    // 2. Persisted known_hosts file (standard OpenSSH matching, including `[host]:port`).
    if let Some(path) = known_hosts_path() {
        return match russh::keys::check_known_hosts_path(host, port, server_key, &path) {
            Ok(true) => Ok(true),
            Ok(false) => {
                append_known_host(&path, host, port, &key_line)?;
                if let Ok(mut mem) = KNOWN_HOSTS_MEM.lock() {
                    mem.insert(mem_key, key_line);
                }
                log::info!("SSH: trusting host key for {host}:{port} on first use ({fingerprint})");
                Ok(true)
            }
            Err(e) => Err(anyhow!(
                "SSH host key for {host}:{port} does not match the trusted key in {} ({e})",
                path.display()
            )),
        };
    }

    // 3. No persistent storage available: session-lifetime TOFU in memory.
    if let Ok(mut mem) = KNOWN_HOSTS_MEM.lock() {
        mem.insert(mem_key, key_line);
    }
    log::warn!(
        "SSH: no known_hosts storage configured; trusting host key for {host}:{port} for this \
         session only ({fingerprint})"
    );
    Ok(true)
}

impl Handler for RettySshHandler {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        server_public_key: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        let server_key = match server_public_key {
            PublicKeyOrCertificate::PublicKey { key, .. } => key.clone(),
            PublicKeyOrCertificate::Certificate(cert) => {
                PublicKey::new(cert.public_key().clone(), "")
            }
        };
        verify_or_trust_server_key(&self.host, self.port, &server_key).map_err(|e| {
            log::error!("SSH host key verification failed: {e:#}");
            russh::Error::UnknownKey
        })
    }

    async fn disconnected(
        &mut self,
        reason: russh::client::DisconnectReason<Self::Error>,
    ) -> Result<(), Self::Error> {
        log::warn!("russh session disconnected: {:?}", reason);
        Ok(())
    }

    async fn extended_data(
        &mut self,
        channel: russh::ChannelId,
        ext: u32,
        data: &[u8],
        _session: &mut russh::client::Session,
    ) -> Result<(), Self::Error> {
        let msg = String::from_utf8_lossy(data);
        if !msg.trim().is_empty() {
            log::warn!("russh ch={channel:?} stderr(ext={ext}): {}", msg.trim());
        }
        Ok(())
    }
}

fn ssh_pool() -> &'static Mutex<HashMap<String, Arc<Handle<RettySshHandler>>>> {
    static POOL: OnceLock<Mutex<HashMap<String, Arc<Handle<RettySshHandler>>>>> = OnceLock::new();
    POOL.get_or_init(|| Mutex::new(HashMap::new()))
}

pub async fn clear_pooled_session(ssh_authority_raw: &str) {
    let key = ssh_authority_raw.trim().to_string();
    let _ = ssh_pool().lock().await.remove(&key);
}

pub async fn clear_all_pooled_sessions() {
    let handles: Vec<Arc<Handle<RettySshHandler>>> = {
        let mut map = ssh_pool().lock().await;
        map.drain().map(|(_, v)| v).collect()
    };
    for h in handles {
        let _ = h.disconnect(Disconnect::ByApplication, "", "en").await;
    }
}

fn oneshot_semaphore() -> &'static Semaphore {
    static SEM: OnceLock<Semaphore> = OnceLock::new();
    SEM.get_or_init(|| Semaphore::new(2))
}

fn parse_authority(raw: &str) -> Result<(String, String, u16)> {
    let trimmed = raw
        .trim()
        .strip_prefix("ssh://")
        .or_else(|| raw.trim().strip_prefix("SSH://"))
        .unwrap_or(raw.trim())
        .trim_end_matches('/');

    let (user, hostport) = match trimmed.split_once('@') {
        Some((u, hp)) if !u.is_empty() && !hp.is_empty() => (u.to_string(), hp),
        None => ("root".to_string(), trimmed),
        _ => return Err(anyhow!("invalid ssh target: {raw}")),
    };

    let (host, port) = if let Some(rest) = hostport.strip_prefix('[') {
        let (h, tail) = rest
            .split_once(']')
            .ok_or_else(|| anyhow!("unclosed IPv6 bracket in ssh://{raw}"))?;
        let port = if let Some(p) = tail.strip_prefix(':') {
            p.parse::<u16>().context("invalid ssh port")?
        } else {
            22
        };
        (h.to_string(), port)
    } else if let Some((h, p)) = hostport.rsplit_once(':') {
        if !h.contains(':') {
            (h.to_string(), p.parse::<u16>().context("invalid ssh port")?)
        } else {
            (hostport.to_string(), 22)
        }
    } else {
        (hostport.to_string(), 22)
    };

    if host.is_empty() {
        return Err(anyhow!("empty host in ssh://{raw}"));
    }
    Ok((user, host, port))
}

fn make_client_config() -> Arc<client::Config> {
    let mut cfg = client::Config::default();
    cfg.inactivity_timeout = Some(Duration::from_secs(90));
    cfg.keepalive_interval = Some(Duration::from_secs(15));
    cfg.keepalive_max = 3;
    Arc::new(cfg)
}

async fn authenticate_handle(
    handle: &mut Handle<RettySshHandler>,
    user: &str,
    password: Option<&str>,
    key_pem: Option<&str>,
    key_passphrase: Option<&str>,
) -> Result<()> {
    // 1. Try private key if provided
    if let Some(pem) = key_pem.filter(|p| !p.trim().is_empty()) {
        log::info!("russh: trying private key auth for user '{user}'");
        let key_pair = Arc::new(
            decode_secret_key(pem, key_passphrase)
                .map_err(|e| anyhow!("Failed to decode SSH private key: {e}"))?,
        );
        let hash_alg = if key_pair.algorithm().is_rsa() {
            Some(HashAlg::Sha256)
        } else {
            None
        };
        let key_with_alg = PrivateKeyWithHashAlg::new(key_pair.clone(), hash_alg);
        match handle.authenticate_publickey(user, key_with_alg).await {
            Ok(AuthResult::Success) => return Ok(()),
            Ok(other) => log::warn!("russh: public key rejected for '{user}': {other:?}"),
            Err(e) => log::warn!("russh: public key error for '{user}': {e:?}"),
        }
        // Fallback to default RSA SHA-1 only if SHA-256 was rejected by an older server
        if hash_alg.is_some() {
            let legacy = PrivateKeyWithHashAlg::new(key_pair, None);
            if matches!(
                handle.authenticate_publickey(user, legacy).await,
                Ok(AuthResult::Success)
            ) {
                return Ok(());
            }
        }
    }

    // 2. Try password auth if provided
    if let Some(pw) = password.filter(|p| !p.is_empty()) {
        log::info!("russh: trying password auth for user '{user}'");
        match handle.authenticate_password(user, pw).await {
            Ok(AuthResult::Success) => return Ok(()),
            Ok(other) => log::warn!("russh: password auth rejected for '{user}' ({other:?}), trying keyboard-interactive"),
            Err(e) => log::warn!("russh: password auth error for '{user}': {e:?}"),
        }

        // 3. Fallback to keyboard-interactive auth (common on macOS / PAM / Tailscale)
        match handle
            .authenticate_keyboard_interactive_start(user, None)
            .await
        {
            Ok(mut resp) => {
                for _ in 0..4 {
                    match resp {
                        KeyboardInteractiveAuthResponse::Success => return Ok(()),
                        KeyboardInteractiveAuthResponse::Failure { .. } => break,
                        KeyboardInteractiveAuthResponse::InfoRequest { prompts, .. } => {
                            let answers: Vec<String> =
                                prompts.iter().map(|_| pw.to_string()).collect();
                            match handle
                                .authenticate_keyboard_interactive_respond(answers)
                                .await
                            {
                                Ok(next) => resp = next,
                                Err(_) => break,
                            }
                        }
                    }
                }
            }
            Err(e) => log::warn!("russh: keyboard-interactive error for '{user}': {e:?}"),
        }
    }

    // 4. Try `none` auth (e.g. Tailscale SSH / passwordless servers)
    if matches!(handle.authenticate_none(user).await, Ok(AuthResult::Success)) {
        return Ok(());
    }

    Err(anyhow!(
        "SSH authentication failed for user '{user}' (configure an SSH private key or password in Host Settings)"
    ))
}

async fn connect_fresh(ssh_authority_raw: &str) -> Result<Arc<Handle<RettySshHandler>>> {
    let (target_auth, jump_spec) = crate::config::split_ssh_authority_and_jump(ssh_authority_raw);
    let stored_auth = crate::ssh::lookup_host_auth(ssh_authority_raw);
    let stored_key = crate::ssh::lookup_host_private_key(ssh_authority_raw);
    let key_pem = stored_key.as_ref().map(|k| k.private_key_pem.as_str());
    let key_pass = stored_key.as_ref().and_then(|k| k.passphrase.as_deref());

    let mut hop_specs: Vec<(String, Option<String>)> = Vec::new();
    if let Some(auth) = stored_auth.as_ref() {
        for hop in &auth.jump_hops {
            if !hop.host.trim().is_empty() {
                hop_specs.push((hop.host.clone(), hop.password.clone()));
            }
        }
    }
    if hop_specs.is_empty() {
        if let Some(j) = jump_spec {
            for part in j.split(',') {
                let p = part.trim();
                if !p.is_empty() {
                    hop_specs.push((p.to_string(), None));
                }
            }
        }
    }

    let cfg = make_client_config();
    let mut prev_handle: Option<Handle<RettySshHandler>> = None;

    // Chain jump hops via direct-tcpip
    for (hop_raw, hop_pw) in hop_specs {
        let (hop_user, hop_host, hop_port) = parse_authority(&hop_raw)?;
        let mut handle = match prev_handle.take() {
            None => tokio::time::timeout(
                Duration::from_secs(12),
                client::connect(
                    cfg.clone(),
                    (hop_host.as_str(), hop_port),
                    RettySshHandler::new(&hop_host, hop_port),
                ),
            )
            .await
            .map_err(|_| anyhow!("SSH jump hop {hop_host}:{hop_port} timed out"))?
            .with_context(|| format!("connecting SSH jump hop {hop_host}:{hop_port}"))?,
            Some(outer) => {
                let ch = outer
                    .channel_open_direct_tcpip(&hop_host, hop_port as u32, "127.0.0.1", 0)
                    .await
                    .with_context(|| format!("opening direct-tcpip to jump {hop_host}:{hop_port}"))?;
                tokio::time::timeout(
                    Duration::from_secs(12),
                    client::connect_stream(
                        cfg.clone(),
                        ch.into_stream(),
                        RettySshHandler::new(&hop_host, hop_port),
                    ),
                )
                .await
                .map_err(|_| anyhow!("SSH tunnel handshake to {hop_host}:{hop_port} timed out"))?
                .with_context(|| format!("SSH handshake to jump {hop_host}:{hop_port}"))?
            }
        };
        authenticate_handle(&mut handle, &hop_user, hop_pw.as_deref(), key_pem, key_pass).await?;
        prev_handle = Some(handle);
    }

    let (target_user, target_host, target_port) = parse_authority(target_auth)?;
    let target_pw = stored_auth
        .as_ref()
        .and_then(|a| a.target_password.as_deref());

    let mut final_handle = match prev_handle.take() {
        None => tokio::time::timeout(
            Duration::from_secs(12),
            client::connect(
                cfg.clone(),
                (target_host.as_str(), target_port),
                RettySshHandler::new(&target_host, target_port),
            ),
        )
        .await
        .map_err(|_| anyhow!("SSH connection to {target_host}:{target_port} timed out"))?
        .map_err(|e| {
            log::warn!("SSH handshake to {target_host}:{target_port} failed: {e:?}");
            anyhow!("SSH {target_host}:{target_port}: {e}")
        })?,
        Some(outer) => {
            let ch = outer
                .channel_open_direct_tcpip(&target_host, target_port as u32, "127.0.0.1", 0)
                .await
                .map_err(|e| anyhow!("SSH jump direct-tcpip {target_host}:{target_port}: {e}"))?;
            tokio::time::timeout(
                Duration::from_secs(12),
                client::connect_stream(
                    cfg.clone(),
                    ch.into_stream(),
                    RettySshHandler::new(&target_host, target_port),
                ),
            )
            .await
            .map_err(|_| anyhow!("SSH tunnel handshake to {target_host}:{target_port} timed out"))?
            .map_err(|e| {
                log::warn!("SSH tunnel handshake to {target_host}:{target_port} failed: {e:?}");
                anyhow!("SSH tunnel {target_host}:{target_port}: {e}")
            })?
        }
    };

    authenticate_handle(&mut final_handle, &target_user, target_pw, key_pem, key_pass).await?;
    Ok(Arc::new(final_handle))
}

async fn get_or_connect(ssh_authority_raw: &str) -> Result<Arc<Handle<RettySshHandler>>> {
    let key = ssh_authority_raw.trim().to_string();
    {
        let pool = ssh_pool().lock().await;
        if let Some(existing) = pool.get(&key) {
            if !existing.is_closed() {
                return Ok(existing.clone());
            }
        }
    }

    let fresh = connect_fresh(ssh_authority_raw).await?;
    let mut pool = ssh_pool().lock().await;
    pool.insert(key, fresh.clone());
    Ok(fresh)
}

/// Open an interactive bidirectional `exec` stdio stream over a pooled `russh` session,
/// returning a shared stderr capture buffer (capped at 4 KiB) alongside the stream so callers
/// can inspect remote errors such as `"rex was not found on this machine"` on early EOF.
pub async fn exec_stream_with_stderr(
    ssh_authority_raw: &str,
    command: &str,
) -> Result<(RusshExecStream, Arc<std::sync::Mutex<Vec<u8>>>)> {
    let handle = get_or_connect(ssh_authority_raw).await?;
    let (active_handle, channel) = match handle.channel_open_session().await {
        Ok(ch) => (handle, ch),
        Err(err) => {
            log::warn!("russh channel_open_session failed ({err:?}); opening fresh handle");
            let fresh = if handle.is_closed() {
                clear_pooled_session(ssh_authority_raw).await;
                get_or_connect(ssh_authority_raw).await?
            } else {
                // Pooled handle is still alive (likely MaxSessions limit) — open an overflow
                // connection without disrupting existing live channels on the pooled handle.
                connect_fresh(ssh_authority_raw).await?
            };
            let ch = fresh
                .channel_open_session()
                .await
                .map_err(|e| anyhow!("open SSH exec session channel: {e}"))?;
            (fresh, ch)
        }
    };
    let ch_id = channel.id();
    channel
        .exec(true, command)
        .await
        .map_err(|e| anyhow!("SSH exec command failed: {e}"))?;

    let stderr_buf: Arc<std::sync::Mutex<Vec<u8>>> = Arc::new(std::sync::Mutex::new(Vec::new()));
    let stderr_sink = stderr_buf.clone();
    let (client_io, bridge_io) = tokio::io::duplex(512 * 1024);
    let (mut bridge_rd, mut bridge_wr) = tokio::io::split(bridge_io);
    tokio::spawn(async move {
        let _keep_handle = active_handle;
        let mut ch = channel;
        let mut wbuf = vec![0u8; 32 * 1024];
        let mut total_rx: usize = 0;
        let mut total_tx: usize = 0;
        loop {
            tokio::select! {
                msg = ch.wait() => {
                    match msg {
                        Some(ChannelMsg::Data { data }) => {
                            total_rx += data.len();
                            if bridge_wr.write_all(&data).await.is_err() {
                                break;
                            }
                        }
                        Some(ChannelMsg::ExtendedData { data, ext }) => {
                            if ext == 1 {
                                if let Ok(mut buf) = stderr_sink.lock() {
                                    let remain = 4096usize.saturating_sub(buf.len());
                                    if remain > 0 {
                                        let take = data.len().min(remain);
                                        buf.extend_from_slice(&data[..take]);
                                    }
                                }
                            }
                            let s = String::from_utf8_lossy(&data);
                            if !s.trim().is_empty() {
                                log::warn!("russh pump ch={ch_id:?} ext={ext}: {}", s.trim());
                            }
                        }
                        Some(ChannelMsg::Eof) => {
                            log::info!("russh pump ch={ch_id:?} EOF (rx={total_rx}, tx={total_tx})");
                            let _ = bridge_wr.shutdown().await;
                            break;
                        }
                        Some(ChannelMsg::Close) => {
                            log::info!("russh pump ch={ch_id:?} Close (rx={total_rx}, tx={total_tx})");
                            let _ = bridge_wr.shutdown().await;
                            break;
                        }
                        Some(ChannelMsg::ExitStatus { exit_status }) => {
                            log::info!("russh pump ch={ch_id:?} ExitStatus={exit_status} (rx={total_rx}, tx={total_tx})");
                        }
                        Some(ChannelMsg::ExitSignal { signal_name, .. }) => {
                            log::warn!("russh pump ch={ch_id:?} ExitSignal={signal_name:?}");
                        }
                        Some(_) => {}
                        None => {
                            log::info!("russh pump ch={ch_id:?} channel stream ended (rx={total_rx}, tx={total_tx})");
                            let _ = bridge_wr.shutdown().await;
                            break;
                        }
                    }
                }
                res = bridge_rd.read(&mut wbuf) => {
                    match res {
                        Ok(0) => {
                            let _ = ch.eof().await;
                            break;
                        }
                        Ok(n) => {
                            total_tx += n;
                            if let Err(e) = ch.data(&wbuf[..n]).await {
                                log::warn!("russh pump ch={ch_id:?} write err: {e:?}");
                                break;
                            }
                        }
                        Err(_) => break,
                    }
                }
            }
        }
        let _ = ch.close().await;
    });

    Ok((RusshExecStream { stream: client_io }, stderr_buf))
}

/// Wait briefly for any trailing `ExtendedData` stderr captured from an `exec_stream_with_stderr`
/// pump and return trimmed diagnostic lines.
pub async fn read_russh_stderr_log(buf: &Arc<std::sync::Mutex<Vec<u8>>>) -> String {
    for _ in 0..6 {
        let non_empty = buf.lock().map(|b| !b.is_empty()).unwrap_or(false);
        if non_empty {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let bytes = buf.lock().map(|b| b.clone()).unwrap_or_default();
    let raw = String::from_utf8_lossy(&bytes);
    raw.replace("\r\n", "\n")
        .replace('\r', "\n")
        .lines()
        .map(str::trim_end)
        .filter(|l| !l.trim().is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

/// Open an interactive bidirectional `exec` stdio stream over a pooled `russh` session.
/// Never disconnects an active pooled session if `MaxSessions` is reached; opens an overflow
/// connection instead so live Control / Data WebSockets are never interrupted.
pub async fn exec_stream(ssh_authority_raw: &str, command: &str) -> Result<RusshExecStream> {
    let (stream, _) = exec_stream_with_stderr(ssh_authority_raw, command).await?;
    Ok(stream)
}

/// Run a remote command over `russh`, streaming both stdout (`Data`) and stderr (`ExtendedData`)
/// chunks in real time to `on_chunk` until completion or cancellation via `cancel_rx`.
pub async fn exec_stream_output_live<F>(
    ssh_authority_raw: &str,
    command: &str,
    mut on_chunk: F,
    mut cancel_rx: tokio::sync::oneshot::Receiver<()>,
) -> Result<i32>
where
    F: FnMut(&[u8]) + Send,
{
    let handle = get_or_connect(ssh_authority_raw).await?;
    let (_active_handle, mut channel) = match handle.channel_open_session().await {
        Ok(ch) => (handle, ch),
        Err(err) => {
            log::warn!("russh live exec channel_open_session failed ({err:?}); opening fresh handle");
            let fresh = if handle.is_closed() {
                clear_pooled_session(ssh_authority_raw).await;
                get_or_connect(ssh_authority_raw).await?
            } else {
                connect_fresh(ssh_authority_raw).await?
            };
            let ch = fresh
                .channel_open_session()
                .await
                .map_err(|e| anyhow!("open SSH exec session channel: {e}"))?;
            (fresh, ch)
        }
    };
    channel
        .exec(true, command)
        .await
        .map_err(|e| anyhow!("SSH exec command failed: {e}"))?;

    let mut exit_code: Option<i32> = None;
    loop {
        tokio::select! {
            _ = &mut cancel_rx => {
                let _ = channel.close().await;
                return Err(anyhow!("Installation cancelled"));
            }
            msg = channel.wait() => {
                match msg {
                    Some(ChannelMsg::Data { data }) => {
                        if !data.is_empty() {
                            on_chunk(&data);
                        }
                    }
                    Some(ChannelMsg::ExtendedData { data, .. }) => {
                        if !data.is_empty() {
                            on_chunk(&data);
                        }
                    }
                    Some(ChannelMsg::ExitStatus { exit_status }) => {
                        exit_code = Some(exit_status as i32);
                    }
                    Some(ChannelMsg::Eof) | Some(ChannelMsg::Close) | None => break,
                    Some(_) => {}
                }
            }
        }
    }
    let _ = channel.close().await;
    Ok(exit_code.unwrap_or(0))
}

/// Run a one-shot remote command over `russh` and collect stdout bytes.
/// Throttled via semaphore so bursty git/shell probes never exhaust OpenSSH `MaxSessions`.
pub async fn exec_output(ssh_authority_raw: &str, command: &str) -> Result<Vec<u8>> {
    use tokio::io::AsyncReadExt;
    let _permit = oneshot_semaphore().acquire().await?;
    let mut stream = exec_stream(ssh_authority_raw, command).await?;
    let mut buf = Vec::new();
    stream.read_to_end(&mut buf).await?;
    Ok(buf)
}

/// Run a one-shot remote command over `russh` and collect `(exit_code, stdout, stderr)`.
/// Enforces `max_stdout_bytes` to guard memory when transferring binary files such as images.
pub async fn exec_output_with_status(
    ssh_authority_raw: &str,
    command: &str,
    max_stdout_bytes: usize,
) -> Result<(Option<u32>, Vec<u8>, Vec<u8>)> {
    let _permit = oneshot_semaphore().acquire().await?;
    let handle = get_or_connect(ssh_authority_raw).await?;
    let (_active_handle, mut channel) = match handle.channel_open_session().await {
        Ok(ch) => (handle, ch),
        Err(err) => {
            log::warn!(
                "russh exec_output_with_status channel_open_session failed ({err:?}); opening fresh handle"
            );
            let fresh = if handle.is_closed() {
                clear_pooled_session(ssh_authority_raw).await;
                get_or_connect(ssh_authority_raw).await?
            } else {
                connect_fresh(ssh_authority_raw).await?
            };
            let ch = fresh
                .channel_open_session()
                .await
                .map_err(|e| anyhow!("open SSH exec session channel: {e}"))?;
            (fresh, ch)
        }
    };
    channel
        .exec(true, command)
        .await
        .map_err(|e| anyhow!("SSH exec command failed: {e}"))?;

    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let mut exit_code: Option<u32> = None;

    while let Some(msg) = channel.wait().await {
        match msg {
            ChannelMsg::Data { data } => {
                if stdout.len().saturating_add(data.len()) > max_stdout_bytes {
                    let _ = channel.close().await;
                    return Err(anyhow!("Remote image exceeds 25 MB preview limit"));
                }
                stdout.extend_from_slice(&data);
            }
            ChannelMsg::ExtendedData { data, .. } => {
                if stderr.len() < 64 * 1024 {
                    stderr.extend_from_slice(&data);
                }
            }
            ChannelMsg::ExitStatus { exit_status } => {
                exit_code = Some(exit_status);
            }
            ChannelMsg::Close => break,
            _ => {}
        }
    }
    let _ = channel.close().await;
    Ok((exit_code, stdout, stderr))
}

/// Run a one-shot remote command over `russh`, streaming `stdin_bytes` to its stdin and returning stdout.
pub async fn exec_with_stdin(
    ssh_authority_raw: &str,
    command: &str,
    stdin_bytes: &[u8],
) -> Result<(Option<u32>, Vec<u8>, Vec<u8>)> {
    let _permit = oneshot_semaphore().acquire().await?;
    let handle = get_or_connect(ssh_authority_raw).await?;
    let (_active_handle, mut channel) = match handle.channel_open_session().await {
        Ok(ch) => (handle, ch),
        Err(err) => {
            log::warn!(
                "russh exec_with_stdin channel_open_session failed ({err:?}); opening fresh handle"
            );
            let fresh = if handle.is_closed() {
                clear_pooled_session(ssh_authority_raw).await;
                get_or_connect(ssh_authority_raw).await?
            } else {
                connect_fresh(ssh_authority_raw).await?
            };
            let ch = fresh
                .channel_open_session()
                .await
                .map_err(|e| anyhow!("open SSH exec session channel: {e}"))?;
            (fresh, ch)
        }
    };
    channel
        .exec(true, command)
        .await
        .map_err(|e| anyhow!("SSH exec command failed: {e}"))?;

    for chunk in stdin_bytes.chunks(32 * 1024) {
        channel
            .data(chunk)
            .await
            .map_err(|e| anyhow!("SSH stdin write failed: {e}"))?;
    }
    channel
        .eof()
        .await
        .map_err(|e| anyhow!("SSH stdin EOF failed: {e}"))?;

    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let mut exit_code: Option<u32> = None;

    while let Some(msg) = channel.wait().await {
        match msg {
            ChannelMsg::Data { data } => {
                if stdout.len() < 64 * 1024 {
                    stdout.extend_from_slice(&data);
                }
            }
            ChannelMsg::ExtendedData { data, .. } => {
                if stderr.len() < 64 * 1024 {
                    stderr.extend_from_slice(&data);
                }
            }
            ChannelMsg::ExitStatus { exit_status } => {
                exit_code = Some(exit_status);
            }
            ChannelMsg::Close => break,
            _ => {}
        }
    }
    let _ = channel.close().await;
    Ok((exit_code, stdout, stderr))
}

/// Newly generated OpenSSH Ed25519 keypair + SHA-256 fingerprint.
#[derive(Debug, Clone, serde::Serialize)]
pub struct GeneratedSshKey {
    pub private_key_pem: String,
    pub public_key: String,
    pub fingerprint: String,
}

/// Generate a fresh Ed25519 OpenSSH keypair in-process (no `ssh-keygen` binary required).
pub fn generate_ed25519_key(comment: &str, passphrase: Option<&str>) -> Result<GeneratedSshKey> {
    let mut rng = russh::keys::key::safe_rng();
    let mut key = russh::keys::PrivateKey::random(&mut rng, russh::keys::Algorithm::Ed25519)
        .map_err(|e| anyhow!("generate Ed25519 SSH key: {e}"))?;
    let clean_comment = comment.trim();
    if !clean_comment.is_empty() {
        key.set_comment(clean_comment);
    }
    let public_key = key
        .public_key()
        .to_openssh()
        .map_err(|e| anyhow!("format OpenSSH public key: {e}"))?;
    let fingerprint = key.public_key().fingerprint(HashAlg::Sha256).to_string();

    let final_key = if let Some(pw) = passphrase.filter(|p| !p.is_empty()) {
        key.encrypt(&mut rng, pw)
            .map_err(|e| anyhow!("encrypt SSH private key: {e}"))?
    } else {
        key
    };
    let private_key_pem = final_key
        .to_openssh(russh::keys::ssh_key::LineEnding::LF)
        .map_err(|e| anyhow!("encode OpenSSH private key PEM: {e}"))?
        .to_string();

    Ok(GeneratedSshKey {
        private_key_pem,
        public_key,
        fingerprint,
    })
}

/// Derive the OpenSSH public key string and SHA-256 fingerprint from an existing private key PEM.
pub fn derive_public_key(private_key_pem: &str, passphrase: Option<&str>) -> Result<(String, String)> {
    let key = decode_secret_key(
        private_key_pem.trim(),
        passphrase.filter(|p| !p.is_empty()),
    )
    .map_err(|e| anyhow!("decode SSH private key: {e}"))?;
    let public_key = key
        .public_key()
        .to_openssh()
        .map_err(|e| anyhow!("format OpenSSH public key: {e}"))?;
    let fingerprint = key.public_key().fingerprint(HashAlg::Sha256).to_string();
    Ok((public_key, fingerprint))
}

async fn install_authorized_key_on_handle(
    handle: &Handle<RettySshHandler>,
    public_key: &str,
    host_desc: &str,
) -> Result<()> {
    let clean = public_key.trim();
    if clean.is_empty() || clean.contains('\n') || clean.contains('\r') || clean.contains('\0') {
        return Err(anyhow!("invalid OpenSSH public key format"));
    }

    let mut ch = handle
        .channel_open_session()
        .await
        .map_err(|e| anyhow!("open SSH session on {host_desc}: {e}"))?;
    // Pass public key via stdin to avoid any shell quoting issues across sh/bash/zsh/fish
    let cmd = "sh -c 'IFS= read -r k && mkdir -p \"$HOME/.ssh\" && chmod 700 \"$HOME/.ssh\" && touch \"$HOME/.ssh/authorized_keys\" && chmod 600 \"$HOME/.ssh/authorized_keys\" && (grep -qxF \"$k\" \"$HOME/.ssh/authorized_keys\" || printf \"%s\\n\" \"$k\" >> \"$HOME/.ssh/authorized_keys\")'";
    ch.exec(true, cmd)
        .await
        .map_err(|e| anyhow!("exec authorized_keys install on {host_desc}: {e}"))?;
    let line = format!("{clean}\n");
    ch.data(line.as_bytes())
        .await
        .map_err(|e| anyhow!("write public key stdin on {host_desc}: {e}"))?;
    ch.eof()
        .await
        .map_err(|e| anyhow!("close stdin on {host_desc}: {e}"))?;

    let mut exit_code: Option<u32> = None;
    let mut stderr_buf = Vec::new();
    let deadline = tokio::time::sleep(Duration::from_secs(12));
    tokio::pin!(deadline);
    loop {
        tokio::select! {
            _ = &mut deadline => {
                let _ = ch.close().await;
                return Err(anyhow!("installing SSH key on {host_desc} timed out"));
            }
            msg = ch.wait() => {
                match msg {
                    Some(ChannelMsg::ExtendedData { data, .. }) => stderr_buf.extend_from_slice(&data),
                    Some(ChannelMsg::ExitStatus { exit_status }) => exit_code = Some(exit_status),
                    Some(ChannelMsg::Close) | None => break,
                    _ => {}
                }
            }
        }
    }
    let _ = ch.close().await;
    if exit_code.unwrap_or(0) != 0 {
        let err_txt = String::from_utf8_lossy(&stderr_buf).trim().to_string();
        return Err(anyhow!(
            "failed installing key on {host_desc} (exit {}){}",
            exit_code.unwrap_or(1),
            if err_txt.is_empty() { String::new() } else { format!(": {err_txt}") }
        ));
    }
    Ok(())
}

/// Connect via `russh` (supporting multi-hop jump hosts with per-hop passwords) and install
/// `public_key` into `~/.ssh/authorized_keys` on every jump hop and the target host (`ssh-copy-id` equivalent).
/// Returns the number of hosts where the key was installed/trusted.
pub async fn copy_key_to_host_and_trust(
    url_raw: &str,
    jump_hops: &[(String, Option<String>)],
    target_password: Option<&str>,
    existing_key_pem: Option<&str>,
    existing_key_passphrase: Option<&str>,
    public_key: &str,
) -> Result<usize> {
    let stripped = url_raw
        .trim()
        .strip_prefix("ssh://")
        .or_else(|| url_raw.trim().strip_prefix("SSH://"))
        .unwrap_or(url_raw.trim());
    let (target_auth, inline_jump) = crate::config::split_ssh_authority_and_jump(stripped);

    let mut hop_specs: Vec<(String, Option<String>)> = jump_hops
        .iter()
        .filter(|(h, _)| !h.trim().is_empty())
        .map(|(h, p)| (h.trim().to_string(), p.clone()))
        .collect();
    if hop_specs.is_empty() {
        if let Some(j) = inline_jump {
            for part in j.split(',') {
                let p = part.trim();
                if !p.is_empty() {
                    hop_specs.push((p.to_string(), None));
                }
            }
        }
    }

    let cfg = make_client_config();
    let mut prev_handle: Option<Handle<RettySshHandler>> = None;
    let mut trusted_count: usize = 0;

    // 1. Chain jump hops and trust the key on each jump hop as well
    for (hop_raw, hop_pw) in &hop_specs {
        let (hop_user, hop_host, hop_port) = parse_authority(hop_raw)?;
        let mut handle = match prev_handle.take() {
            None => tokio::time::timeout(
                Duration::from_secs(12),
                client::connect(
                    cfg.clone(),
                    (hop_host.as_str(), hop_port),
                    RettySshHandler::new(&hop_host, hop_port),
                ),
            )
            .await
            .map_err(|_| anyhow!("SSH jump hop {hop_host}:{hop_port} timed out"))?
            .with_context(|| format!("connecting SSH jump hop {hop_host}:{hop_port}"))?,
            Some(outer) => {
                let ch = outer
                    .channel_open_direct_tcpip(&hop_host, hop_port as u32, "127.0.0.1", 0)
                    .await
                    .with_context(|| format!("opening direct-tcpip to jump {hop_host}:{hop_port}"))?;
                tokio::time::timeout(
                    Duration::from_secs(12),
                    client::connect_stream(
                        cfg.clone(),
                        ch.into_stream(),
                        RettySshHandler::new(&hop_host, hop_port),
                    ),
                )
                .await
                .map_err(|_| anyhow!("SSH tunnel handshake to {hop_host}:{hop_port} timed out"))?
                .with_context(|| format!("SSH handshake to jump {hop_host}:{hop_port}"))?
            }
        };
        authenticate_handle(
            &mut handle,
            &hop_user,
            hop_pw.as_deref(),
            existing_key_pem,
            existing_key_passphrase,
        )
        .await?;
        install_authorized_key_on_handle(&handle, public_key, hop_raw).await?;
        trusted_count += 1;
        prev_handle = Some(handle);
    }

    // 2. Connect to final target host and install the public key
    let (target_user, target_host, target_port) = parse_authority(&target_auth)?;
    let mut final_handle = match prev_handle.take() {
        None => tokio::time::timeout(
            Duration::from_secs(12),
            client::connect(
                cfg.clone(),
                (target_host.as_str(), target_port),
                RettySshHandler::new(&target_host, target_port),
            ),
        )
        .await
        .map_err(|_| anyhow!("SSH connection to {target_host}:{target_port} timed out"))?
        .with_context(|| format!("connecting SSH {target_host}:{target_port}"))?,
        Some(outer) => {
            let ch = outer
                .channel_open_direct_tcpip(&target_host, target_port as u32, "127.0.0.1", 0)
                .await
                .with_context(|| format!("opening direct-tcpip to {target_host}:{target_port}"))?;
            tokio::time::timeout(
                Duration::from_secs(12),
                client::connect_stream(
                    cfg.clone(),
                    ch.into_stream(),
                    RettySshHandler::new(&target_host, target_port),
                ),
            )
            .await
            .map_err(|_| anyhow!("SSH tunnel handshake to {target_host}:{target_port} timed out"))?
            .with_context(|| format!("SSH tunnel {target_host}:{target_port}"))?
        }
    };

    authenticate_handle(
        &mut final_handle,
        &target_user,
        target_password,
        existing_key_pem,
        existing_key_passphrase,
    )
    .await?;
    install_authorized_key_on_handle(&final_handle, public_key, &target_auth).await?;
    trusted_count += 1;

    let _ = final_handle.disconnect(Disconnect::ByApplication, "", "en").await;
    // Clear pooled SSH session so next reconnect authenticates immediately with the new key
    clear_all_pooled_sessions().await;

    Ok(trusted_count)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rex::control::ControlClient;
    use crate::rex::data::{run_block_stream, LiveTerminalState};
    use crate::rex::protocol::{SessionList, SessionView, TicketResult, TERMINAL_SUBPROTOCOL};
    use serde_json::json;

    const TEST_KEY_A: &str = "ssh-ed25519 \
        AAAAC3NzaC1lZDI1NTE5AAAAIHZGwckQpQvcWqDhMXKFpgY6C7EimHXfz+tTrJ1cgW0q";
    const TEST_KEY_B: &str = "ssh-ed25519 \
        AAAAC3NzaC1lZDI1NTE5AAAAIFnjQfUNDM4k5vSgpzVHOsRmZFI7Vgz8AL3BetLM8ykI";

    /// The TOFU stores are process-global; serialize tests that mutate them.
    static TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn host_key_tofu_round_trip_and_change_detection() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!(
            "retty-known-hosts-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("known_hosts");
        set_known_hosts_path(Some(file.clone()));

        let key_a = PublicKey::from_openssh(TEST_KEY_A).unwrap();
        let key_b = PublicKey::from_openssh(TEST_KEY_B).unwrap();

        // First use: trust + persist (non-default ports record as `[host]:port`).
        assert!(verify_or_trust_server_key("example.com", 2222, &key_a).unwrap());
        assert!(file.exists());
        assert!(std::fs::read_to_string(&file)
            .unwrap()
            .contains("[example.com]:2222"));

        // Same key: still accepted; changed key for the same host: refused.
        assert!(verify_or_trust_server_key("example.com", 2222, &key_a).unwrap());
        assert!(verify_or_trust_server_key("example.com", 2222, &key_b).is_err());

        // A different host starts a fresh trust chain (bare `host` for port 22).
        assert!(verify_or_trust_server_key("other.example.com", 22, &key_b).unwrap());
        assert!(std::fs::read_to_string(&file)
            .unwrap()
            .contains("other.example.com ssh-ed25519"));

        set_known_hosts_path(None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn host_key_rejects_changed_key_from_persisted_known_hosts() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!(
            "retty-known-hosts-persist-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("known_hosts");

        // Simulate a key trusted before a "restart": write the standard known_hosts
        // line directly and use a host not yet seen by the in-process cache.
        let key_a = PublicKey::from_openssh(TEST_KEY_A).unwrap();
        let key_b = PublicKey::from_openssh(TEST_KEY_B).unwrap();
        std::fs::write(
            &file,
            format!("[persist.example.com]:2200 {}\n", key_a.to_openssh().unwrap()),
        )
        .unwrap();
        set_known_hosts_path(Some(file.clone()));

        // Matching key accepted; changed key refused even with a cold in-process cache.
        assert!(verify_or_trust_server_key("persist.example.com", 2200, &key_a).unwrap());
        assert!(verify_or_trust_server_key("persist.example.com", 2200, &key_b).is_err());

        set_known_hosts_path(None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    #[ignore]
    async fn probe_live_ssh_handshake() {
        let target = std::env::var("RETTY_TEST_SSH").unwrap_or_else(|_| "zfu@192.168.111.2".into());
        if let Ok(home) = std::env::var("HOME") {
            let p = format!("{home}/.ssh/id_rsa");
            if let Ok(pem) = std::fs::read_to_string(&p) {
                eprintln!("[probe] loaded id_rsa len={}", pem.len());
                crate::ssh::set_host_private_key(
                    &format!("ssh://{target}"),
                    Some(crate::ssh::HostSshKey {
                        private_key_pem: pem,
                        passphrase: None,
                    }),
                );
            }
        }
        let base_url = format!("ssh://{target}");
        eprintln!("[probe] connecting control to {base_url}...");
        let (ctrl, _ev_rx, _closed_rx) =
            tokio::time::timeout(Duration::from_secs(8), ControlClient::connect(&base_url, None))
                .await
                .expect("control connect timeout")
                .expect("control connect");
        eprintln!("[probe] control connected!");
        let list: SessionList = ctrl.call_as("session.list", None).await.expect("session.list");
        let sid = list.sessions[0].session_id.clone();
        let view: SessionView = ctrl
            .call_as("session.view", Some(json!({"session_id": sid})))
            .await
            .expect("session.view");
        let bid = view.windows[0].layers[0].blocks[0].block_id.clone();
        eprintln!("[probe] Testing data stream on session={sid} block={bid}");

        let state = LiveTerminalState::new(100, 32, 0xE6E8EC, 0x17181B, 0x5B9BF8);
        let (tx, rx) = tokio::sync::watch::channel(false);
        let st2 = state.clone();
        let handle = tokio::spawn(async move {
            run_block_stream(
                base_url,
                st2,
                (0xE6E8EC, 0x17181B, 0x5B9BF8),
                move || {
                    let c = ctrl.clone();
                    let sid = sid.clone();
                    let bid = bid.clone();
                    async move {
                        let res: TicketResult = c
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
                        eprintln!("[probe] Got ticket len={}", res.ticket.len());
                        Ok(res.ticket)
                    }
                },
                rx,
            )
            .await;
        });

        for i in 0..8 {
            tokio::time::sleep(Duration::from_millis(400)).await;
            let f = state.snapshot_frame();
            eprintln!(
                "[probe] tick {i}: status={:?} gen={} cols={} rows={} utf8_len={} sample={:?}",
                state.status(),
                state.frame_gen(),
                f.cols,
                f.rows,
                f.utf8.len(),
                f.plain_text().chars().take(60).collect::<String>()
            );
        }
        let _ = tx.send(true);
        let _ = tokio::time::timeout(Duration::from_secs(2), handle).await;
    }
}
