use crate::config::{HostConfig, JumpHopConfig};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use tokio::process::Command;

/// Internal env var used when Retty invokes itself as OpenSSH's `SSH_ASKPASS` helper (legacy single password).
pub const ASKPASS_SECRET_ENV: &str = "RETTY_SSH_ASKPASS_SECRET";
/// Internal env var carrying the JSON-encoded multi-hop + target credential chain for `SSH_ASKPASS`.
pub const ASKPASS_CHAIN_ENV: &str = "RETTY_SSH_ASKPASS_CHAIN";
/// Internal env var pointing to a tiny per-spawn cursor file so multi-hop generic prompts advance in order.
pub const ASKPASS_STATE_ENV: &str = "RETTY_SSH_ASKPASS_STATE";

static ASKPASS_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HostSshAuth {
    /// Ordered jump hops (each with optional per-hop password).
    pub jump_hops: Vec<JumpHopConfig>,
    /// Optional password for the final target host.
    pub target_password: Option<String>,
}

impl HostSshAuth {
    pub fn has_any_password(&self) -> bool {
        self.target_password.as_deref().is_some_and(|p| !p.is_empty())
            || self
                .jump_hops
                .iter()
                .any(|h| h.password.as_deref().is_some_and(|p| !p.is_empty()))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AskpassEntry {
    /// Lowercase candidate tokens (`user@host`, `host`, resolved `~/.ssh/config` `HostName`, etc.).
    pub match_tokens: Vec<String>,
    /// Optional password for this hop/target (`None` means key / agent auth only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AskpassChain {
    /// Ordered entries: `[hop1, hop2, ..., final_target]`.
    pub entries: Vec<AskpassEntry>,
}

fn auth_store() -> &'static Mutex<HashMap<String, HostSshAuth>> {
    static STORE: OnceLock<Mutex<HashMap<String, HostSshAuth>>> = OnceLock::new();
    STORE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn canonical_ssh_key(url_or_authority: &str) -> Option<String> {
    let trimmed = url_or_authority.trim();
    if trimmed.is_empty() {
        return None;
    }
    let after = if trimmed.len() >= 6 && trimmed[..6].eq_ignore_ascii_case("ssh://") {
        &trimmed[6..]
    } else if trimmed.contains("://") {
        return None;
    } else {
        trimmed
    };
    let (auth, jump) = crate::config::split_ssh_authority_and_jump(after);
    if auth.is_empty() {
        return None;
    }
    Some(match jump {
        Some(j) if !j.is_empty() => format!("{auth}?jump={j}"),
        _ => auth.to_string(),
    })
}

/// Register or clear SSH credentials (target + multi-hop jump passwords) for a configured host.
/// Passwords are never embedded in URLs, logs, or error messages.
pub fn set_host_auth(cfg: &HostConfig) {
    let transport_url = cfg.transport_url();
    let auth = HostSshAuth {
        jump_hops: cfg.effective_jump_hops(),
        target_password: cfg.ssh_password.clone().filter(|p| !p.is_empty()),
    };
    let opt = if auth.has_any_password() {
        Some(auth.clone())
    } else {
        None
    };
    set_host_auth_raw(&transport_url, opt);
    if let Some(backup_url) = cfg.backup_transport_url() {
        let backup_auth = HostSshAuth {
            jump_hops: Vec::new(),
            target_password: cfg.ssh_password.clone().filter(|p| !p.is_empty()),
        };
        set_host_auth_raw(
            &backup_url,
            if backup_auth.has_any_password() {
                Some(backup_auth)
            } else {
                None
            },
        );
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HostSshKey {
    pub private_key_pem: String,
    pub passphrase: Option<String>,
}

fn key_store() -> &'static Mutex<HashMap<String, HostSshKey>> {
    static STORE: OnceLock<Mutex<HashMap<String, HostSshKey>>> = OnceLock::new();
    STORE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Register or clear an in-memory SSH private key (PEM / OpenSSH format) for a host transport URL.
/// Keys are kept strictly in memory and never serialized to plaintext config files.
pub fn set_host_private_key(transport_url: &str, key: Option<HostSshKey>) {
    let Some(canonical) = canonical_ssh_key(transport_url) else {
        return;
    };
    if let Ok(mut map) = key_store().lock() {
        match key.filter(|k| !k.private_key_pem.trim().is_empty()) {
            Some(k) => {
                map.insert(canonical, k);
            }
            None => {
                map.remove(&canonical);
            }
        }
    }
}

/// Look up an in-memory SSH private key for a raw `ssh_authority` (with optional `?jump=...`).
pub fn lookup_host_private_key(ssh_authority_raw: &str) -> Option<HostSshKey> {
    let key = canonical_ssh_key(ssh_authority_raw)?;
    let map = key_store().lock().ok()?;
    if let Some(k) = map.get(&key) {
        return Some(k.clone());
    }
    let (auth_part, _) = crate::config::split_ssh_authority_and_jump(&key);
    map.get(auth_part).cloned()
}

/// Clear any stored in-memory SSH password/jump credentials for a transport URL.
pub fn clear_host_auth(transport_url: &str) {
    set_host_auth_raw(transport_url, None);
}

pub fn set_host_auth_raw(transport_url: &str, auth: Option<HostSshAuth>) {
    let Some(key) = canonical_ssh_key(transport_url) else {
        return;
    };
    if let Ok(mut map) = auth_store().lock() {
        match auth.filter(|a| a.has_any_password()) {
            Some(a) => {
                map.insert(key, a);
            }
            None => {
                map.remove(&key);
            }
        }
    }
}

/// Legacy single-password setter kept for convenience and unit tests.
#[allow(dead_code)]
pub fn set_host_password(transport_url: &str, password: Option<&str>) {
    let auth = password.filter(|p| !p.is_empty()).map(|pw| HostSshAuth {
        jump_hops: Vec::new(),
        target_password: Some(pw.to_string()),
    });
    set_host_auth_raw(transport_url, auth);
}

/// Look up in-memory SSH credentials for a raw `ssh_authority` (with optional `?jump=...`).
pub fn lookup_host_auth(ssh_authority_raw: &str) -> Option<HostSshAuth> {
    let key = canonical_ssh_key(ssh_authority_raw)?;
    let map = auth_store().lock().ok()?;
    if let Some(auth) = map.get(&key) {
        return Some(auth.clone());
    }
    let (auth_part, _) = crate::config::split_ssh_authority_and_jump(&key);
    map.get(auth_part).cloned()
}

/// Legacy single-password lookup.
#[allow(dead_code)]
pub fn lookup_host_password(ssh_authority_raw: &str) -> Option<String> {
    lookup_host_auth(ssh_authority_raw).and_then(|a| a.target_password)
}

/// Extract `(Option<user>, host)` from an SSH authority spec like `user@host:2222`, `[::1]:22`, or `alias`.
fn parse_user_and_host(spec: &str) -> (Option<String>, String) {
    let s = spec
        .trim()
        .strip_prefix("ssh://")
        .or_else(|| spec.trim().strip_prefix("SSH://"))
        .unwrap_or(spec.trim())
        .trim_end_matches('/');
    let (user, hostport) = match s.split_once('@') {
        Some((u, hp)) if !u.is_empty() && !hp.is_empty() => (Some(u.to_ascii_lowercase()), hp),
        _ => (None, s),
    };
    let host = if let Some(rest) = hostport.strip_prefix('[') {
        rest.split_once(']')
            .map(|(h, _)| h)
            .unwrap_or(hostport)
            .to_ascii_lowercase()
    } else if let Some((h, port)) = hostport.rsplit_once(':') {
        if port.chars().all(|c| c.is_ascii_digit()) && !h.contains(':') {
            h.to_ascii_lowercase()
        } else {
            hostport.to_ascii_lowercase()
        }
    } else {
        hostport.to_ascii_lowercase()
    };
    (user, host)
}

#[derive(Clone, Debug, Default)]
struct SshConfigAliasInfo {
    hostname: Option<String>,
    user: Option<String>,
}

/// Lightweight parser of `~/.ssh/config` to resolve `Host` aliases to their `HostName` and `User`
/// so OpenSSH prompts like `ops@10.0.1.5's password:` match a configured jump alias like `bastion`.
fn load_ssh_config_aliases() -> HashMap<String, SshConfigAliasInfo> {
    let Some(home) = dirs::home_dir() else {
        return HashMap::new();
    };
    let path = home.join(".ssh/config");
    let Ok(text) = std::fs::read_to_string(path) else {
        return HashMap::new();
    };
    parse_ssh_config_aliases(&text)
}

fn parse_ssh_config_aliases(text: &str) -> HashMap<String, SshConfigAliasInfo> {
    let mut map: HashMap<String, SshConfigAliasInfo> = HashMap::new();
    let mut current_hosts: Vec<String> = Vec::new();
    for raw_line in text.lines() {
        let line = raw_line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let mut parts = line.split_whitespace();
        let Some(key) = parts.next() else {
            continue;
        };
        let rest: Vec<&str> = parts.collect();
        if rest.is_empty() {
            continue;
        }
        if key.eq_ignore_ascii_case("host") {
            current_hosts = rest
                .into_iter()
                .filter(|p| !p.contains('*') && !p.contains('?') && !p.starts_with('!'))
                .map(|p| p.to_ascii_lowercase())
                .collect();
        } else if key.eq_ignore_ascii_case("hostname") {
            let val = rest[0].to_ascii_lowercase();
            for h in &current_hosts {
                map.entry(h.clone()).or_default().hostname.get_or_insert_with(|| val.clone());
            }
        } else if key.eq_ignore_ascii_case("user") {
            let val = rest[0].to_ascii_lowercase();
            for h in &current_hosts {
                map.entry(h.clone()).or_default().user.get_or_insert_with(|| val.clone());
            }
        }
    }
    map
}

fn build_match_tokens(spec: &str, aliases: &HashMap<String, SshConfigAliasInfo>) -> Vec<String> {
    let (explicit_user, raw_host) = parse_user_and_host(spec);
    let mut tokens = Vec::new();
    let mut push_uniq = |s: String| {
        if !s.is_empty() && !tokens.contains(&s) {
            tokens.push(s);
        }
    };
    let resolved = aliases.get(&raw_host);
    let eff_user = explicit_user
        .clone()
        .or_else(|| resolved.and_then(|r| r.user.clone()));

    if let Some(ref u) = eff_user {
        push_uniq(format!("{u}@{raw_host}"));
    }
    push_uniq(raw_host.clone());

    if let Some(info) = resolved {
        if let Some(ref hn) = info.hostname {
            if let Some(ref u) = eff_user {
                push_uniq(format!("{u}@{hn}"));
            }
            push_uniq(hn.clone());
        }
    }
    tokens
}

fn build_askpass_chain(
    ssh_authority_raw: &str,
    auth: &HostSshAuth,
    aliases: &HashMap<String, SshConfigAliasInfo>,
) -> AskpassChain {
    let (target_auth, raw_jump) = crate::config::split_ssh_authority_and_jump(ssh_authority_raw);
    let mut entries = Vec::new();

    if !auth.jump_hops.is_empty() {
        for hop in &auth.jump_hops {
            if !hop.host.trim().is_empty() {
                entries.push(AskpassEntry {
                    match_tokens: build_match_tokens(&hop.host, aliases),
                    password: hop.password.clone().filter(|p| !p.is_empty()),
                });
            }
        }
    } else if let Some(jump_str) = raw_jump {
        for hop in jump_str.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            entries.push(AskpassEntry {
                match_tokens: build_match_tokens(hop, aliases),
                password: None,
            });
        }
    }

    entries.push(AskpassEntry {
        match_tokens: build_match_tokens(target_auth, aliases),
        password: auth.target_password.clone().filter(|p| !p.is_empty()),
    });

    AskpassChain { entries }
}

fn create_askpass_state_file() -> Option<PathBuf> {
    let dir = std::env::temp_dir().join("retty-askpass");
    let _ = std::fs::create_dir_all(&dir);
    // Best-effort cleanup of stale state files (> 5 min old)
    if let Ok(rd) = std::fs::read_dir(&dir) {
        let now = std::time::SystemTime::now();
        for ent in rd.flatten() {
            if let Ok(meta) = ent.metadata() {
                if let Ok(modified) = meta.modified() {
                    if now.duration_since(modified).map(|d| d.as_secs() > 300).unwrap_or(false) {
                        let _ = std::fs::remove_file(ent.path());
                    }
                }
            }
        }
    }
    let seq = ASKPASS_SEQ.fetch_add(1, Ordering::Relaxed);
    let path = dir.join(format!("s-{}-{seq}.state", std::process::id()));
    let _ = std::fs::write(&path, "0");
    Some(path)
}

/// Apply authentication arguments & environment to an OpenSSH `Command`.
/// - When no password is configured (neither target nor any jump hop): sets `-o BatchMode=yes`.
/// - When target OR any jump hop has a password: configures OpenSSH `SSH_ASKPASS` pointing back
///   to Retty itself with `SSH_ASKPASS_REQUIRE=force`, `-o BatchMode=no`, `-o NumberOfPasswordPrompts=1`,
///   `-o StrictHostKeyChecking=accept-new`, and passes the ordered multi-hop credential chain in
///   `RETTY_SSH_ASKPASS_CHAIN` + per-invocation cursor file in `RETTY_SSH_ASKPASS_STATE`.
pub fn configure_ssh_auth(cmd: &mut Command, ssh_authority_raw: &str) -> bool {
    let auth = lookup_host_auth(ssh_authority_raw);
    configure_ssh_auth_with_chain(cmd, ssh_authority_raw, auth.as_ref())
}

pub fn configure_ssh_auth_with_chain(
    cmd: &mut Command,
    ssh_authority_raw: &str,
    auth: Option<&HostSshAuth>,
) -> bool {
    // Never flash a console window when spawning background `ssh.exe` subprocesses on Windows.
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let Some(auth) = auth.filter(|a| a.has_any_password()) else {
        cmd.args(["-o", "BatchMode=yes"]);
        return false;
    };

    cmd.args([
        "-o",
        "BatchMode=no",
        "-o",
        "PasswordAuthentication=yes",
        "-o",
        "KbdInteractiveAuthentication=yes",
        "-o",
        "NumberOfPasswordPrompts=1",
        "-o",
        "StrictHostKeyChecking=accept-new",
    ]);

    if let Ok(exe) = std::env::current_exe() {
        let aliases = load_ssh_config_aliases();
        let chain = build_askpass_chain(ssh_authority_raw, auth, &aliases);
        cmd.env("SSH_ASKPASS", exe);
        cmd.env("SSH_ASKPASS_REQUIRE", "force");
        cmd.env("DISPLAY", "retty:0");
        if let Ok(json) = serde_json::to_string(&chain) {
            cmd.env(ASKPASS_CHAIN_ENV, json);
        }
        if let Some(state_path) = create_askpass_state_file() {
            cmd.env(ASKPASS_STATE_ENV, state_path);
        }
        if let Some(ref pw) = auth.target_password {
            cmd.env(ASKPASS_SECRET_ENV, pw);
        }
    }
    true
}

#[allow(dead_code)]
pub fn configure_ssh_auth_with_password(cmd: &mut Command, password: Option<&str>) -> bool {
    let auth = password.filter(|p| !p.is_empty()).map(|pw| HostSshAuth {
        jump_hops: Vec::new(),
        target_password: Some(pw.to_string()),
    });
    configure_ssh_auth_with_chain(cmd, "target", auth.as_ref())
}

/// Drain multi-line SSH stderr output into a readable diagnostic log (up to 8 KiB, bounded wait).
pub async fn read_ssh_stderr_log(stderr: Option<tokio::process::ChildStderr>) -> String {
    let Some(mut se) = stderr else {
        return String::new();
    };
    use tokio::io::AsyncReadExt;
    let mut collected = Vec::<u8>::new();
    let mut chunk = [0u8; 2048];
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(450);

    loop {
        let now = tokio::time::Instant::now();
        if now >= deadline || collected.len() >= 8192 {
            break;
        }
        let step_wait = if collected.is_empty() {
            deadline - now
        } else {
            (deadline - now).min(std::time::Duration::from_millis(120))
        };
        match tokio::time::timeout(step_wait, se.read(&mut chunk)).await {
            Ok(Ok(0)) => break,
            Ok(Ok(n)) => {
                let take = n.min(8192 - collected.len());
                collected.extend_from_slice(&chunk[..take]);
            }
            _ => break,
        }
    }

    let raw = String::from_utf8_lossy(&collected);
    raw.replace("\r\n", "\n")
        .replace('\r', "\n")
        .lines()
        .map(str::trim_end)
        .filter(|l| !l.trim().is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(windows)]
fn open_delete_on_close_temp_file(label: &str) -> std::io::Result<std::fs::File> {
    use std::os::windows::fs::OpenOptionsExt;

    const FILE_ATTRIBUTE_TEMPORARY: u32 = 0x0000_0100;
    const FILE_FLAG_DELETE_ON_CLOSE: u32 = 0x0400_0000;
    const FILE_SHARE_ALL: u32 = 0x0000_0001 | 0x0000_0002 | 0x0000_0004;

    let dir = std::env::temp_dir().join("retty-ssh-io");
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join(format!(
        "s-{}-{}-{label}.tmp",
        std::process::id(),
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .share_mode(FILE_SHARE_ALL)
        .custom_flags(FILE_ATTRIBUTE_TEMPORARY | FILE_FLAG_DELETE_ON_CLOSE)
        .open(path)
}

/// Run a one-shot `ssh` command with `stdin = null`, capturing `stdout` and `stderr` under a
/// bounded timeout.
///
/// On Windows, inbox `OpenSSH_for_Windows_9.5p2` (`C:\Windows\System32\OpenSSH\ssh.exe`) hangs
/// indefinitely in `chan_shutdown_write` when `stdout` or `stderr` is an anonymous pipe
/// (`Stdio::piped()`). Redirecting `stdout`/`stderr` to temporary `FILE_FLAG_DELETE_ON_CLOSE`
/// file handles avoids the pipe-shutdown hang while keeping I/O in OS page cache and
/// guaranteeing automatic file cleanup on handle drop.
pub async fn run_ssh_command_output(
    mut cmd: Command,
    timeout_dur: std::time::Duration,
    timeout_msg: &str,
) -> anyhow::Result<std::process::Output> {
    #[cfg(not(windows))]
    {
        cmd.stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        let out = tokio::time::timeout(timeout_dur, cmd.output())
            .await
            .map_err(|_| anyhow::anyhow!("{timeout_msg}"))??;
        Ok(out)
    }

    #[cfg(windows)]
    {
        let mut stdout_file = open_delete_on_close_temp_file("out")?;
        let mut stderr_file = open_delete_on_close_temp_file("err")?;
        let child_out = stdout_file.try_clone()?;
        let child_err = stderr_file.try_clone()?;

        cmd.stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::from(child_out))
            .stderr(std::process::Stdio::from(child_err))
            .kill_on_drop(true);

        let mut child = cmd.spawn()?;
        drop(cmd);

        let status = match tokio::time::timeout(timeout_dur, child.wait()).await {
            Ok(res) => res?,
            Err(_) => {
                let _ = child.start_kill();
                let _ = child.wait().await;
                return Err(anyhow::anyhow!("{timeout_msg}"));
            }
        };
        drop(child);

        let (stdout, stderr) =
            tokio::task::spawn_blocking(move || -> std::io::Result<(Vec<u8>, Vec<u8>)> {
                use std::io::{Read, Seek, SeekFrom};

                let mut out_buf = Vec::new();
                stdout_file.seek(SeekFrom::Start(0))?;
                stdout_file.read_to_end(&mut out_buf)?;

                let mut err_buf = Vec::new();
                stderr_file.seek(SeekFrom::Start(0))?;
                stderr_file.read_to_end(&mut err_buf)?;

                Ok((out_buf, err_buf))
            })
            .await
            .map_err(|e| anyhow::anyhow!("SSH output reader task failed: {e}"))??;

        Ok(std::process::Output {
            status,
            stdout,
            stderr,
        })
    }
}

/// Run a one-shot `ssh` command while streaming combined `stdout` and `stderr` chunks live to
/// `on_chunk`, supporting cooperative cancellation via `cancel_rx`.
///
/// On Windows, avoids `OpenSSH_for_Windows_9.5p2`'s anonymous-pipe shutdown hang by redirecting
/// `stdout`/`stderr` to temporary `FILE_FLAG_DELETE_ON_CLOSE` files and polling appended bytes
/// every 150ms while the child runs.
#[cfg(not(feature = "mobile-ssh"))]
pub async fn run_ssh_command_streaming<F>(
    mut cmd: Command,
    mut on_chunk: F,
    mut cancel_rx: tokio::sync::oneshot::Receiver<()>,
) -> anyhow::Result<i32>
where
    F: FnMut(&[u8]) + Send + 'static,
{
    #[cfg(not(windows))]
    {
        use tokio::io::AsyncReadExt as _;

        cmd.stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);

        let mut child = cmd.spawn()?;
        let mut stdout = child.stdout.take();
        let mut stderr = child.stderr.take();
        let mut out_buf = [0u8; 4096];
        let mut err_buf = [0u8; 4096];

        loop {
            if stdout.is_none() && stderr.is_none() {
                break;
            }
            tokio::select! {
                _ = &mut cancel_rx => {
                    let _ = child.start_kill();
                    let _ = child.wait().await;
                    return Err(anyhow::anyhow!("Installation cancelled"));
                }
                res = async {
                    match stdout.as_mut() {
                        Some(s) => s.read(&mut out_buf).await,
                        None => std::future::pending().await,
                    }
                }, if stdout.is_some() => {
                    match res {
                        Ok(0) | Err(_) => { stdout = None; }
                        Ok(n) => on_chunk(&out_buf[..n]),
                    }
                }
                res = async {
                    match stderr.as_mut() {
                        Some(s) => s.read(&mut err_buf).await,
                        None => std::future::pending().await,
                    }
                }, if stderr.is_some() => {
                    match res {
                        Ok(0) | Err(_) => { stderr = None; }
                        Ok(n) => on_chunk(&err_buf[..n]),
                    }
                }
            }
        }

        let status = tokio::select! {
            _ = &mut cancel_rx => {
                let _ = child.start_kill();
                let _ = child.wait().await;
                return Err(anyhow::anyhow!("Installation cancelled"));
            }
            st = child.wait() => st?,
        };
        Ok(status.code().unwrap_or(-1))
    }

    #[cfg(windows)]
    {
        use std::io::{Read, Seek, SeekFrom};

        let mut stdout_file = open_delete_on_close_temp_file("stream-out")?;
        let mut stderr_file = open_delete_on_close_temp_file("stream-err")?;
        let child_out = stdout_file.try_clone()?;
        let child_err = stderr_file.try_clone()?;

        cmd.stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::from(child_out))
            .stderr(std::process::Stdio::from(child_err))
            .kill_on_drop(true);

        let mut child = cmd.spawn()?;
        drop(cmd);

        let mut out_pos: u64 = 0;
        let mut err_pos: u64 = 0;
        let mut drain_new = |f: &mut std::fs::File, pos: &mut u64, cb: &mut F| {
            if f.seek(SeekFrom::Start(*pos)).is_ok() {
                let mut buf = Vec::new();
                if let Ok(n) = f.read_to_end(&mut buf) {
                    if n > 0 {
                        *pos += n as u64;
                        cb(&buf);
                    }
                }
            }
        };

        let mut ticker = tokio::time::interval(std::time::Duration::from_millis(150));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

        let status = loop {
            tokio::select! {
                _ = &mut cancel_rx => {
                    let _ = child.start_kill();
                    let _ = child.wait().await;
                    return Err(anyhow::anyhow!("Installation cancelled"));
                }
                st = child.wait() => {
                    break st?;
                }
                _ = ticker.tick() => {
                    drain_new(&mut stdout_file, &mut out_pos, &mut on_chunk);
                    drain_new(&mut stderr_file, &mut err_pos, &mut on_chunk);
                }
            }
        };
        drop(child);

        drain_new(&mut stdout_file, &mut out_pos, &mut on_chunk);
        drain_new(&mut stderr_file, &mut err_pos, &mut on_chunk);

        Ok(status.code().unwrap_or(-1))
    }
}

#[cfg(unix)]
fn tracked_child_pids() -> &'static Mutex<std::collections::HashSet<u32>> {
    static PIDS: OnceLock<Mutex<std::collections::HashSet<u32>>> = OnceLock::new();
    PIDS.get_or_init(|| Mutex::new(std::collections::HashSet::new()))
}

/// RAII guard tracking a spawned long-lived child process (`ssh`, `hc connect`, `rex dial-stdio`)
/// so `cleanup_ssh_on_exit` can terminate it cleanly inside macOS `applicationWillTerminate:`
/// before `exit(0)` (when Rust destructors on `main()` locals do not run).
pub(crate) struct TrackedChildPid {
    #[cfg(unix)]
    pid: Option<u32>,
}

impl TrackedChildPid {
    pub(crate) fn new(pid: Option<u32>) -> Self {
        #[cfg(unix)]
        {
            if let Some(p) = pid {
                if let Ok(mut g) = tracked_child_pids().lock() {
                    g.insert(p);
                }
            }
            Self { pid }
        }
        #[cfg(not(unix))]
        {
            let _ = pid;
            Self {}
        }
    }
}

impl Drop for TrackedChildPid {
    fn drop(&mut self) {
        #[cfg(unix)]
        if let Some(p) = self.pid {
            if let Ok(mut g) = tracked_child_pids().lock() {
                g.remove(&p);
            }
        }
    }
}

#[cfg(unix)]
fn ssh_control_dir() -> PathBuf {
    dirs::cache_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("retty-ssh")
}

/// Compute a process-namespaced OpenSSH `ControlPath` socket under `~/Library/Caches/retty-ssh/`
/// (or `$XDG_CACHE_HOME/retty-ssh/`). Namespacing by PID keeps sockets short (well under macOS's
/// 104-byte `sun_path` limit), prevents concurrent Retty instances from clobbering each other's
/// mux masters, and allows `cleanup_ssh_on_exit` to close every mux master belonging to this
/// process's macOS launchd coalition on quit.
#[cfg(unix)]
pub(crate) fn ssh_control_path_for(prefix: &str, key: &str) -> Option<PathBuf> {
    let dir = ssh_control_dir();
    let _ = std::fs::create_dir_all(&dir);
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    key.hash(&mut hasher);
    let h = hasher.finish();
    let pid = std::process::id();
    // 12 hex chars (48 bits) keeps the full path compact even with long home directories.
    Some(dir.join(format!("p{pid}-{prefix}-{:012x}", h & 0xFFFF_FFFF_FFFF)))
}

#[cfg(unix)]
fn close_control_sockets_parallel(paths: Vec<PathBuf>, max_wait: std::time::Duration) {
    if paths.is_empty() {
        return;
    }
    let mut children: Vec<std::process::Child> = Vec::with_capacity(paths.len());
    for sock in &paths {
        if let Ok(child) = std::process::Command::new("ssh")
            .args([
                "-O",
                "exit",
                "-o",
                "BatchMode=yes",
                "-o",
                "ConnectTimeout=1",
                "-o",
                &format!("ControlPath={}", sock.display()),
                "_",
            ])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
        {
            children.push(child);
        }
    }
    let deadline = std::time::Instant::now() + max_wait;
    while !children.is_empty() && std::time::Instant::now() < deadline {
        children.retain_mut(|c| matches!(c.try_wait(), Ok(None)));
        if !children.is_empty() {
            std::thread::sleep(std::time::Duration::from_millis(15));
        }
    }
    for mut c in children {
        let _ = c.kill();
        let _ = c.wait();
    }
    for sock in paths {
        let _ = std::fs::remove_file(sock);
    }
}

#[cfg(unix)]
fn is_pid_alive(pid: u32) -> bool {
    extern "C" {
        fn kill(pid: i32, sig: i32) -> i32;
    }
    let rc = unsafe { kill(pid as i32, 0) };
    if rc == 0 {
        return true;
    }
    // ESRCH (3 on macOS & Linux) means process does not exist; EPERM means it exists.
    std::io::Error::last_os_error().raw_os_error() != Some(3)
}

/// Synchronously terminate all direct child SSH/transport processes and OpenSSH `ControlMaster`
/// `[mux]` daemons owned by this Retty process. Called from `cx.on_app_quit` so no lingering
/// processes remain in `com.retty.app`'s macOS coalition after quit (which otherwise causes the
/// Dock to show "Running in Background").
#[cfg(unix)]
pub fn cleanup_ssh_on_exit() {
    extern "C" {
        fn kill(pid: i32, sig: i32) -> i32;
    }
    const SIGTERM: i32 = 15;

    // 1. Terminate tracked direct child processes (`ssh`, `hc connect`, `rex dial-stdio`).
    if let Ok(mut g) = tracked_child_pids().lock() {
        for pid in g.drain() {
            if pid > 1 {
                unsafe {
                    kill(pid as i32, SIGTERM);
                }
            }
        }
    }

    // 2. Gracefully exit all OpenSSH `ControlMaster` `[mux]` daemons owned by this PID.
    let dir = ssh_control_dir();
    let my_prefix = format!("p{}-", std::process::id());
    let mut owned_sockets = Vec::new();
    if let Ok(entries) = std::fs::read_dir(&dir) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            if name.to_string_lossy().starts_with(&my_prefix) {
                owned_sockets.push(entry.path());
            }
        }
    }
    close_control_sockets_parallel(owned_sockets, std::time::Duration::from_millis(450));
}

#[cfg(not(unix))]
pub fn cleanup_ssh_on_exit() {}

/// Best-effort startup sweep of orphaned `p<dead_pid>-*` OpenSSH control sockets left behind
/// if a previous Retty instance crashed or was force-killed.
#[cfg(unix)]
pub fn cleanup_orphaned_ssh_sockets() {
    let dir = ssh_control_dir();
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return;
    };
    let my_pid = std::process::id();
    let mut orphaned = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let s = name.to_string_lossy();
        if let Some(rest) = s.strip_prefix('p') {
            if let Some((pid_str, _)) = rest.split_once('-') {
                if let Ok(pid) = pid_str.parse::<u32>() {
                    if pid != my_pid && !is_pid_alive(pid) {
                        orphaned.push(entry.path());
                    }
                }
            }
        }
    }
    close_control_sockets_parallel(orphaned, std::time::Duration::from_millis(600));
}

#[cfg(not(unix))]
pub fn cleanup_orphaned_ssh_sockets() {}

/// Remove any cached Unix OpenSSH `ControlMaster` sockets for an authority so updated credentials
/// (e.g. a newly edited SSH password or jump hop password) take effect immediately on reconnect.
#[cfg(unix)]
pub fn clear_ssh_control_sockets(ssh_authority_raw: &str) {
    let Some(key) = canonical_ssh_key(ssh_authority_raw) else {
        return;
    };
    let mut paths = Vec::new();
    for prefix in ["c", "hc"] {
        if let Some(p) = ssh_control_path_for(prefix, &key) {
            if p.exists() {
                paths.push(p);
            }
        }
        if key != ssh_authority_raw {
            if let Some(p) = ssh_control_path_for(prefix, ssh_authority_raw) {
                if p.exists() && !paths.contains(&p) {
                    paths.push(p);
                }
            }
        }
    }
    close_control_sockets_parallel(paths, std::time::Duration::from_millis(300));
}

#[cfg(not(unix))]
pub fn clear_ssh_control_sockets(_ssh_authority_raw: &str) {}

/// Extract `(Option<user@host>, Option<host>)` from common OpenSSH password / kbd-interactive prompts:
/// - `alice@10.0.1.5's password: `
/// - `(alice@bastion.corp) Password: `
/// - `Password for alice@host:`
/// - `alice@host password:`
fn extract_prompt_target(prompt: &str) -> (Option<String>, Option<String>) {
    let lower = prompt.to_ascii_lowercase();
    for raw_tok in lower.split(|c: char| {
        c.is_whitespace() || matches!(c, '(' | ')' | '\'' | '"' | ',' | ';' | '?')
    }) {
        let tok = raw_tok.trim_end_matches(':').trim_end_matches("'s");
        if let Some((u, h)) = tok.split_once('@') {
            let h_clean = h.trim_matches(['[', ']', ':']);
            if !u.is_empty() && !h_clean.is_empty() {
                return (Some(format!("{u}@{h_clean}")), Some(h_clean.to_string()));
            }
        }
    }
    // Check `Password for <host>:`
    if let Some(after) = lower.split(" for ").nth(1) {
        if let Some(tok) = after.split_whitespace().next() {
            let h = tok.trim_matches([':', '\'', '"', '(', ')', '[', ']']);
            if !h.is_empty() {
                return (None, Some(h.to_string()));
            }
        }
    }
    (None, None)
}

/// Resolve the `SSH_ASKPASS` reply for a prompt given a multi-hop `AskpassChain` and mutable step cursor.
/// Returns `Some(reply)` if handled, or `None` if the matched hop intentionally has no password configured.
pub fn askpass_response_for_chain(
    prompt: &str,
    chain: &AskpassChain,
    cursor: &mut usize,
) -> Option<String> {
    let lower = prompt.to_ascii_lowercase();
    if lower.contains("continue connecting") || lower.contains("(yes/no") {
        return Some("yes".to_string());
    }

    let (prompt_user_host, prompt_host) = extract_prompt_target(prompt);

    // Helper: search indices starting from `*cursor` first (preserving hop order), then earlier entries
    let ordered_indices = || {
        let n = chain.entries.len();
        let start = (*cursor).min(n);
        (start..n).chain(0..start)
    };

    // Pass 1a: Exact `user@host` match
    if let Some(ref uh) = prompt_user_host {
        for idx in ordered_indices() {
            if chain.entries[idx].match_tokens.iter().any(|t| t == uh) {
                *cursor = (idx + 1).min(chain.entries.len());
                return chain.entries[idx].password.clone();
            }
        }
    }

    // Pass 1b: Hostname match (handles different username or resolved ~/.ssh/config HostName)
    if let Some(ref h) = prompt_host {
        for idx in ordered_indices() {
            if chain.entries[idx].match_tokens.iter().any(|t| t == h) {
                *cursor = (idx + 1).min(chain.entries.len());
                return chain.entries[idx].password.clone();
            }
        }
    }

    // Pass 2: Ordered sequential fallback (handles generic `"Password:"` / PAM prompts or unknown aliases)
    for idx in (*cursor).min(chain.entries.len())..chain.entries.len() {
        if let Some(ref pw) = chain.entries[idx].password {
            *cursor = idx + 1;
            return Some(pw.clone());
        }
    }

    None
}

/// Format the response printed by Retty's built-in `SSH_ASKPASS` helper for a single-secret prompt.
pub fn askpass_response_for_prompt(prompt: &str, secret: &str) -> String {
    let lower = prompt.to_ascii_lowercase();
    if lower.contains("continue connecting") || lower.contains("(yes/no") {
        "yes".to_string()
    } else {
        secret.to_string()
    }
}

/// If invoked by OpenSSH as `$SSH_ASKPASS` (signaled by `RETTY_SSH_ASKPASS_CHAIN` or `RETTY_SSH_ASKPASS_SECRET`),
/// print the credential response to stdout and return `true` so `main()` exits immediately
/// before initializing GPUI or creating any desktop window.
pub fn maybe_run_askpass_helper() -> bool {
    let prompt = std::env::args().nth(1).unwrap_or_default();

    if let Ok(chain_json) = std::env::var(ASKPASS_CHAIN_ENV) {
        let state_path = std::env::var(ASKPASS_STATE_ENV).ok();
        let mut cursor = state_path
            .as_deref()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|s| s.trim().parse::<usize>().ok())
            .unwrap_or(0);

        if let Ok(chain) = serde_json::from_str::<AskpassChain>(&chain_json) {
            match askpass_response_for_chain(&prompt, &chain, &mut cursor) {
                Some(reply) => {
                    if let Some(ref p) = state_path {
                        let _ = std::fs::write(p, cursor.to_string());
                    }
                    use std::io::Write;
                    let mut out = std::io::stdout().lock();
                    let _ = writeln!(out, "{reply}");
                    let _ = out.flush();
                    return true;
                }
                None => {
                    // Explicitly fail askpass (non-zero exit) rather than spawning a GUI window or sending a wrong password.
                    std::process::exit(1);
                }
            }
        }
        std::process::exit(1);
    }

    let Ok(secret) = std::env::var(ASKPASS_SECRET_ENV) else {
        return false;
    };
    let reply = askpass_response_for_prompt(&prompt, &secret);
    use std::io::Write;
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{reply}");
    let _ = out.flush();
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stores_and_looks_up_ssh_passwords_without_leaking_into_urls() {
        let url = "ssh://ops@10.20.30.40:2222?jump=bastion";
        set_host_password(url, Some("s3cr3t!pass"));
        assert_eq!(
            lookup_host_password("ops@10.20.30.40:2222?jump=bastion").as_deref(),
            Some("s3cr3t!pass")
        );
        // Clearing removes the secret
        set_host_password(url, None);
        assert_eq!(lookup_host_password("ops@10.20.30.40:2222?jump=bastion"), None);
    }

    #[test]
    fn askpass_helper_answers_password_and_hostkey_prompts_safely() {
        assert_eq!(
            askpass_response_for_prompt("alice@example.com's password: ", "hunter2"),
            "hunter2"
        );
        assert_eq!(
            askpass_response_for_prompt("Password:", "p@ss with spaces"),
            "p@ss with spaces"
        );
        assert_eq!(
            askpass_response_for_prompt(
                "Are you sure you want to continue connecting (yes/no/[fingerprint])? ",
                "hunter2"
            ),
            "yes"
        );
    }

    #[test]
    fn multi_hop_askpass_chain_matches_each_hop_alias_and_generic_prompts() {
        let ssh_cfg = r#"
Host bastion
    HostName 10.0.1.5
    User ops

Host relay
    HostName 10.0.2.9
    User netadmin
"#;
        let aliases = parse_ssh_config_aliases(ssh_cfg);
        let auth = HostSshAuth {
            jump_hops: vec![
                JumpHopConfig {
                    host: "bastion".into(),
                    password: Some("hop1-pass".into()),
                },
                JumpHopConfig {
                    host: "relay".into(),
                    password: None, // key auth on hop 2
                },
                JumpHopConfig {
                    host: "root@10.0.3.20:2222".into(),
                    password: Some("hop3-pass".into()),
                },
            ],
            target_password: Some("target-pass".into()),
        };
        let chain = build_askpass_chain(
            "dev@prod.internal?jump=bastion,relay,root@10.0.3.20:2222",
            &auth,
            &aliases,
        );
        let mut cursor = 0usize;

        // Host key prompt for hop1 does NOT advance cursor
        assert_eq!(
            askpass_response_for_chain(
                "Are you sure you want to continue connecting (yes/no/[fingerprint])? ",
                &chain,
                &mut cursor,
            )
            .as_deref(),
            Some("yes")
        );
        assert_eq!(cursor, 0);

        // Hop 1 prompt using resolved HostName 10.0.1.5
        assert_eq!(
            askpass_response_for_chain("ops@10.0.1.5's password: ", &chain, &mut cursor).as_deref(),
            Some("hop1-pass")
        );
        assert_eq!(cursor, 1);

        // Hop 2 uses key auth (no prompt); Hop 3 sends generic PAM "Password:"
        assert_eq!(
            askpass_response_for_chain("Password: ", &chain, &mut cursor).as_deref(),
            Some("hop3-pass")
        );
        assert_eq!(cursor, 3);

        // Final target prompt
        assert_eq!(
            askpass_response_for_chain("(dev@prod.internal) Password: ", &chain, &mut cursor)
                .as_deref(),
            Some("target-pass")
        );
        assert_eq!(cursor, 4);
    }

    #[test]
    fn multi_hop_askpass_enables_when_only_jump_hop_has_password() {
        let auth = HostSshAuth {
            jump_hops: vec![JumpHopConfig {
                host: "ops@bastion".into(),
                password: Some("bastion-pw".into()),
            }],
            target_password: None,
        };
        let mut cmd = Command::new("ssh");
        assert!(configure_ssh_auth_with_chain(
            &mut cmd,
            "dev@internal?jump=ops@bastion",
            Some(&auth)
        ));
        let args: Vec<String> = cmd
            .as_std()
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert!(args.contains(&"BatchMode=no".to_string()));
        let envs: HashMap<String, String> = cmd
            .as_std()
            .get_envs()
            .filter_map(|(k, v)| {
                Some((
                    k.to_string_lossy().into_owned(),
                    v?.to_string_lossy().into_owned(),
                ))
            })
            .collect();
        assert!(envs.contains_key(ASKPASS_CHAIN_ENV));
        assert!(envs.contains_key(ASKPASS_STATE_ENV));
        assert_eq!(envs.get("SSH_ASKPASS_REQUIRE").map(String::as_str), Some("force"));
    }

    #[test]
    fn configure_ssh_auth_toggles_batch_mode_and_askpass() {
        let mut cmd_key = Command::new("ssh");
        assert!(!configure_ssh_auth_with_password(&mut cmd_key, None));
        let args_key: Vec<String> = cmd_key
            .as_std()
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert!(args_key.contains(&"BatchMode=yes".to_string()));

        let mut cmd_pw = Command::new("ssh");
        assert!(configure_ssh_auth_with_password(&mut cmd_pw, Some("my-pass")));
        let args_pw: Vec<String> = cmd_pw
            .as_std()
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert!(args_pw.contains(&"BatchMode=no".to_string()));
        assert!(args_pw.contains(&"NumberOfPasswordPrompts=1".to_string()));
        assert!(args_pw.contains(&"StrictHostKeyChecking=accept-new".to_string()));
        let envs: HashMap<String, String> = cmd_pw
            .as_std()
            .get_envs()
            .filter_map(|(k, v)| {
                Some((
                    k.to_string_lossy().into_owned(),
                    v?.to_string_lossy().into_owned(),
                ))
            })
            .collect();
        assert_eq!(envs.get("SSH_ASKPASS_REQUIRE").map(String::as_str), Some("force"));
        assert_eq!(envs.get(ASKPASS_SECRET_ENV).map(String::as_str), Some("my-pass"));
        assert!(envs.contains_key(ASKPASS_CHAIN_ENV));
        assert!(envs.contains_key("SSH_ASKPASS"));
    }

    #[tokio::test]
    async fn run_ssh_command_output_captures_stdout_and_stderr() {
        #[cfg(windows)]
        let cmd = {
            let mut c = Command::new("cmd");
            c.args(["/C", "echo HELLO & echo ERR 1>&2"])
                .creation_flags(0x0800_0000);
            c
        };
        #[cfg(not(windows))]
        let cmd = {
            let mut c = Command::new("sh");
            c.args(["-c", "printf HELLO; printf ERR >&2"]);
            c
        };

        let out = run_ssh_command_output(
            cmd,
            std::time::Duration::from_secs(5),
            "test command timed out",
        )
        .await
        .expect("run_ssh_command_output failed");
        assert!(out.status.success(), "status={:?}", out.status);
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stdout.contains("HELLO"), "stdout={stdout:?}");
        assert!(stderr.contains("ERR"), "stderr={stderr:?}");
    }

    #[tokio::test]
    #[ignore]
    async fn live_ssh_command_output_discover_smoke() {
        let ssh_url = std::env::var("RETTY_TEST_SSH_URL")
            .expect("set RETTY_TEST_SSH_URL=ssh://user@host");
        let cwd = std::env::var("RETTY_TEST_CWD").unwrap_or_else(|_| "/tmp".to_string());
        let pids = std::env::var("RETTY_TEST_PIDS").unwrap_or_else(|_| "[]".to_string());
        let remote_cmd = crate::state::host::Backend::build_unix_ssh_remote_command(
            crate::agent_chat::remote::DISCOVER_SESSIONS_SH,
            &[&cwd, "agy", "", "[]", &pids],
            true,
        );
        assert!(
            remote_cmd.len() < 16_000,
            "compressed remote_cmd unexpectedly large: {}",
            remote_cmd.len()
        );
        let mut cmd = Command::new("ssh");
        cmd.args([
            "-T",
            "-o",
            "BatchMode=yes",
            "-o",
            "ConnectTimeout=6",
            "-o",
            "ClearAllForwardings=yes",
        ]);
        #[cfg(windows)]
        cmd.creation_flags(0x0800_0000);
        cmd.arg("--").arg(&ssh_url).arg(&remote_cmd);

        let started = std::time::Instant::now();
        let out = run_ssh_command_output(
            cmd,
            std::time::Duration::from_secs(8),
            "live SSH discover timed out",
        )
        .await
        .expect("live SSH discover failed");
        let elapsed = started.elapsed();
        assert!(
            out.status.success(),
            "rc={:?} stderr={}",
            out.status.code(),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            elapsed < std::time::Duration::from_secs(5),
            "took too long: {elapsed:?}"
        );
        let parsed: serde_json::Value =
            serde_json::from_slice(&out.stdout).expect("stdout must be valid JSON");
        assert!(
            parsed.get("candidates").and_then(|v| v.as_array()).is_some(),
            "missing candidates array: {parsed}"
        );
        println!(
            "live_ssh_command_output_discover_smoke OK in {}ms: exact_session_id={:?} candidates={}",
            elapsed.as_millis(),
            parsed.get("exact_session_id"),
            parsed["candidates"].as_array().map(|a| a.len()).unwrap_or(0)
        );
    }
}
