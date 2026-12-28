use crate::config::{HostBackend, HostConfig};
use crate::rex::control::ControlClient;
use crate::rex::protocol::{TicketResult, TERMINAL_CREATOR};
use crate::rex::stream::{decode_reply, encode_hello, reject_reason_text, DataReply};
use crate::rex::transport::connect_ws;
use crate::rex::upload::BYTES_SUBPROTOCOL;
use anyhow::{anyhow, Context, Result};
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::json;
use std::process::Stdio;
use tokio::process::Command;
use tokio::time::{timeout, Duration};
use tokio_tungstenite::tungstenite::Message;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GitWorktree {
    /// Absolute worktree path as reported by `git worktree list --porcelain`.
    pub path: String,
    /// Directory basename (e.g. `Retty`, `Retty-feat-search`).
    pub dir_name: String,
    /// Branch name (e.g. `main`, `feat/search`), or short SHA when detached.
    pub branch: String,
    /// True for the primary/main worktree (the first non-bare entry reported by git).
    pub is_main: bool,
    pub is_detached: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GitRepoWorktrees {
    /// Normalized path of the primary repository worktree (or bare repo root).
    pub repo_root: String,
    /// Basename of `repo_root` (e.g. `Retty`).
    pub repo_name: String,
    /// All non-bare worktrees in the repository, primary first.
    pub worktrees: Vec<GitWorktree>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HostGitTarget {
    Local,
    Ssh { authority_raw: String },
    RexApi {
        base_url: String,
        session_id: String,
        block_id: String,
    },
    Unsupported,
}

impl HostGitTarget {
    pub fn from_host(cfg: &HostConfig) -> Self {
        Self::from_host_url(cfg, &cfg.transport_url())
    }

    pub fn from_host_url(cfg: &HostConfig, active_url: &str) -> Self {
        let fallback = cfg.transport_url();
        let trimmed = if !active_url.trim().is_empty() {
            active_url.trim()
        } else {
            fallback.trim()
        };
        if let Some(rest) = trimmed
            .strip_prefix("ssh://")
            .or_else(|| trimmed.strip_prefix("herdr-ssh://"))
        {
            if !rest.is_empty() {
                return Self::Ssh {
                    authority_raw: rest.to_string(),
                };
            }
        }
        if trimmed.starts_with("http://")
            || trimmed.starts_with("https://")
            || trimmed.starts_with("ws://")
            || trimmed.starts_with("wss://")
        {
            return Self::Unsupported;
        }
        if trimmed.is_empty()
            || trimmed.starts_with("local://")
            || trimmed.starts_with("herdr-local://")
            || cfg.is_local_rex()
            || cfg.is_local_herdr_core()
        {
            return Self::Local;
        }
        Self::Unsupported
    }

    /// Resolve a Git target for a host, falling back to Rex's built-in terminal filesystem RPC
    /// (`list_dir` + `download_begin`) for `http(s)://` / `ws(s)://` Rex hosts where SSH isn't configured
    /// (including when a host has failed over to an HTTP/Tailscale backup URL).
    pub fn from_host_with_rex_anchor(
        cfg: &HostConfig,
        active_url: &str,
        rex_anchor: Option<(String, String)>,
    ) -> Self {
        let base = Self::from_host_url(cfg, active_url);
        if !matches!(base, Self::Unsupported) {
            return base;
        }
        if cfg.backend == HostBackend::Rex {
            let url = active_url.trim();
            if !url.is_empty() {
                if let Some((session_id, block_id)) = rex_anchor {
                    return Self::RexApi {
                        base_url: url.to_string(),
                        session_id,
                        block_id,
                    };
                }
            }
        }
        Self::Unsupported
    }
}

/// Normalize a path for cross-platform prefix comparison (forward slashes, no trailing slash,
/// lowercased Windows drive letter).
pub fn normalize_path_key(path: &str) -> String {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let mut s = trimmed.replace('\\', "/");
    // Collapse redundant trailing slashes unless root (`/`, `C:/`)
    while s.len() > 1 && s.ends_with('/') && !(s.len() == 3 && s.as_bytes()[1] == b':') {
        s.pop();
    }
    // Normalize Windows drive letter to lowercase so `D:/dev` matches `d:/dev`
    if s.len() >= 2 && s.as_bytes()[1] == b':' {
        let mut bytes = s.into_bytes();
        bytes[0] = bytes[0].to_ascii_lowercase();
        s = String::from_utf8(bytes).unwrap_or_default();
    }
    s
}

/// Return the display basename of a Unix or Windows path.
pub fn path_basename(path: &str) -> String {
    let norm = normalize_path_key(path);
    norm.rsplit('/')
        .find(|seg| !seg.is_empty())
        .unwrap_or(&norm)
        .to_string()
}

/// True when `path` looks like a Windows drive path (`C:\...` or `C:/...`).
pub fn is_windows_path(path: &str) -> bool {
    let b = path.as_bytes();
    b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':'
}

/// Suggest a sibling worktree directory path for `branch` next to `repo_root`.
/// Example: `/Users/zfu/proj/Retty` + `feat/worktree` -> `/Users/zfu/proj/Retty-feat-worktree`.
pub fn suggest_worktree_path(repo_root: &str, branch: &str) -> String {
    let trimmed_root = repo_root.trim().trim_end_matches(['/', '\\']);
    let clean_branch: String = branch
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '-'
            }
        })
        .collect::<String>()
        .trim_matches('-')
        .to_string();
    let suffix = if clean_branch.is_empty() {
        "worktree".to_string()
    } else {
        clean_branch
    };
    let sep = if is_windows_path(trimmed_root) && trimmed_root.contains('\\') {
        '\\'
    } else {
        '/'
    };
    let base = path_basename(trimmed_root);
    let parent = match trimmed_root.rfind(['/', '\\']) {
        Some(0) => "/",
        Some(idx) => &trimmed_root[..idx],
        None => "",
    };
    if parent.is_empty() {
        format!("{base}-{suffix}")
    } else if parent == "/" {
        format!("/{base}-{suffix}")
    } else {
        format!("{parent}{sep}{base}-{suffix}")
    }
}

/// Parse `git worktree list --porcelain` output into a `GitRepoWorktrees`.
pub fn parse_worktree_porcelain(output: &str) -> Option<GitRepoWorktrees> {
    let mut worktrees: Vec<GitWorktree> = Vec::new();
    let mut bare_root: Option<String> = None;

    let mut cur_path: Option<String> = None;
    let mut cur_head: Option<String> = None;
    let mut cur_branch: Option<String> = None;
    let mut cur_detached = false;
    let mut cur_bare = false;
    let mut cur_prunable = false;

    let flush = |cur_path: &mut Option<String>,
                 cur_head: &mut Option<String>,
                 cur_branch: &mut Option<String>,
                 cur_detached: &mut bool,
                 cur_bare: &mut bool,
                 cur_prunable: &mut bool,
                 bare_root: &mut Option<String>,
                 worktrees: &mut Vec<GitWorktree>| {
        if let Some(path) = cur_path.take() {
            if *cur_bare {
                if bare_root.is_none() {
                    *bare_root = Some(path);
                }
            } else if !*cur_prunable {
                let branch = cur_branch.take().unwrap_or_else(|| {
                    cur_head
                        .as_deref()
                        .map(|h| h.chars().take(7).collect())
                        .filter(|s: &String| !s.is_empty())
                        .unwrap_or_else(|| "HEAD".to_string())
                });
                let dir_name = path_basename(&path);
                let is_main = worktrees.is_empty() && bare_root.is_none();
                worktrees.push(GitWorktree {
                    path,
                    dir_name,
                    branch,
                    is_main,
                    is_detached: *cur_detached,
                });
            }
        }
        *cur_head = None;
        *cur_branch = None;
        *cur_detached = false;
        *cur_bare = false;
        *cur_prunable = false;
    };

    for raw_line in output.lines() {
        let line = raw_line.trim_end_matches('\r');
        if line.is_empty() {
            flush(
                &mut cur_path,
                &mut cur_head,
                &mut cur_branch,
                &mut cur_detached,
                &mut cur_bare,
                &mut cur_prunable,
                &mut bare_root,
                &mut worktrees,
            );
            continue;
        }
        if let Some(p) = line.strip_prefix("worktree ") {
            cur_path = Some(p.trim().to_string());
        } else if let Some(h) = line.strip_prefix("HEAD ") {
            cur_head = Some(h.trim().to_string());
        } else if let Some(b) = line.strip_prefix("branch ") {
            let trimmed = b.trim();
            let short = trimmed
                .strip_prefix("refs/heads/")
                .unwrap_or(trimmed)
                .to_string();
            cur_branch = Some(short);
        } else if line == "detached" {
            cur_detached = true;
        } else if line == "bare" {
            cur_bare = true;
        } else if line.starts_with("prunable") {
            cur_prunable = true;
        }
    }
    flush(
        &mut cur_path,
        &mut cur_head,
        &mut cur_branch,
        &mut cur_detached,
        &mut cur_bare,
        &mut cur_prunable,
        &mut bare_root,
        &mut worktrees,
    );

    if worktrees.is_empty() {
        return None;
    }
    let repo_root = bare_root.unwrap_or_else(|| worktrees[0].path.clone());
    let repo_name = path_basename(&repo_root);
    Some(GitRepoWorktrees {
        repo_root,
        repo_name,
        worktrees,
    })
}

/// Find the most specific worktree in `repo` whose path contains `cwd`.
pub fn match_worktree_for_cwd<'a>(repo: &'a GitRepoWorktrees, cwd: &str) -> Option<&'a GitWorktree> {
    let cwd_norm = normalize_path_key(cwd);
    if cwd_norm.is_empty() {
        return None;
    }
    let mut best: Option<(&GitWorktree, usize)> = None;
    for wt in &repo.worktrees {
        let wt_norm = normalize_path_key(&wt.path);
        if wt_norm.is_empty() {
            continue;
        }
        let matches = if is_windows_path(&wt_norm) || is_windows_path(&cwd_norm) {
            let wt_l = wt_norm.to_ascii_lowercase();
            let cwd_l = cwd_norm.to_ascii_lowercase();
            cwd_l == wt_l
                || (cwd_l.starts_with(&wt_l) && cwd_l.as_bytes().get(wt_l.len()) == Some(&b'/'))
        } else {
            cwd_norm == wt_norm
                || (cwd_norm.starts_with(&wt_norm)
                    && cwd_norm.as_bytes().get(wt_norm.len()) == Some(&b'/'))
        };
        if matches && best.is_none_or(|(_, len)| wt_norm.len() > len) {
            best = Some((wt, wt_norm.len()));
        }
    }
    best.map(|(wt, _)| wt)
}

/// Expand leading `~` locally when running local `git`.
fn expand_local_cwd(cwd: &str) -> String {
    if let Some(rest) = cwd.strip_prefix("~/") {
        if let Some(home) = dirs::home_dir() {
            return home.join(rest).to_string_lossy().to_string();
        }
    } else if cwd == "~" {
        if let Some(home) = dirs::home_dir() {
            return home.to_string_lossy().to_string();
        }
    }
    cwd.to_string()
}

fn shell_quote_posix(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

fn shell_quote_windows(s: &str) -> String {
    format!("\"{}\"", s.replace('"', "\\\""))
}

async fn run_git_command(target: &HostGitTarget, cwd: &str, args: &[&str]) -> Result<(bool, String, String)> {
    match target {
        HostGitTarget::Unsupported => Err(anyhow!("Git worktree commands are not supported for this host type")),
        HostGitTarget::RexApi { .. } => Err(anyhow!(
            "Creating or deleting worktrees requires a local:// or ssh:// host connection"
        )),
        HostGitTarget::Local => {
            let expanded = expand_local_cwd(cwd);
            let mut cmd = Command::new("git");
            cmd.arg("-C").arg(&expanded).args(args);
            cmd.stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true);
            #[cfg(windows)]
            {
                const CREATE_NO_WINDOW: u32 = 0x08000000;
                cmd.creation_flags(CREATE_NO_WINDOW);
            }
            let out = timeout(Duration::from_secs(10), cmd.output())
                .await
                .context("local git command timed out")?
                .context("spawning local git")?;
            Ok((
                out.status.success(),
                String::from_utf8_lossy(&out.stdout).to_string(),
                String::from_utf8_lossy(&out.stderr).to_string(),
            ))
        }
        HostGitTarget::Ssh { authority_raw } => {
            let (ssh_authority, jump_host) = crate::config::split_ssh_authority_and_jump(authority_raw);
            let ssh_target = format!("ssh://{ssh_authority}");
            let mut cmd = Command::new("ssh");
            cmd.args([
                "-T",
                "-o",
                "ClearAllForwardings=yes",
                "-o",
                "ForwardAgent=no",
                "-o",
                "ConnectTimeout=5",
            ]);
            crate::ssh::configure_ssh_auth(&mut cmd, authority_raw);
            if let Some(jump) = jump_host {
                if let Some(j) = crate::config::normalize_jump_host(jump).map_err(|e| anyhow!(e))? {
                    cmd.arg("-J").arg(j);
                }
            }
            #[cfg(unix)]
            {
                if let Some(ctl) = crate::rex::transport::ssh_control_path(authority_raw) {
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

            let remote_cmd = if is_windows_path(cwd) {
                let mut parts = vec![
                    "git".to_string(),
                    "-C".to_string(),
                    shell_quote_windows(cwd),
                ];
                for a in args {
                    parts.push(shell_quote_windows(a));
                }
                parts.join(" ")
            } else {
                // Handle leading `~` gracefully in remote POSIX shells
                let cwd_expr = if let Some(rest) = cwd.strip_prefix("~/") {
                    format!("\"$HOME\"/{}", shell_quote_posix(rest))
                } else if cwd == "~" {
                    "\"$HOME\"".to_string()
                } else {
                    shell_quote_posix(cwd)
                };
                let mut parts = vec!["git".to_string(), "-C".to_string(), cwd_expr];
                for a in args {
                    parts.push(shell_quote_posix(a));
                }
                parts.join(" ")
            };

            #[cfg(feature = "mobile-ssh")]
            {
                let _ = (&ssh_target, &mut cmd);
                let out = timeout(
                    Duration::from_secs(12),
                    crate::ssh_russh::exec_output(authority_raw, &remote_cmd),
                )
                .await
                .context("remote git command timed out")??;
                return Ok((true, String::from_utf8_lossy(&out).to_string(), String::new()));
            }

            #[cfg(not(feature = "mobile-ssh"))]
            {
                cmd.arg("--").arg(&ssh_target).arg(remote_cmd);
                let out = crate::ssh::run_ssh_command_output(
                    cmd,
                    Duration::from_secs(12),
                    "remote git command timed out",
                )
                .await
                .with_context(|| format!("spawning ssh git to {ssh_target}"))?;
                Ok((
                    out.status.success(),
                    String::from_utf8_lossy(&out.stdout).to_string(),
                    String::from_utf8_lossy(&out.stderr).to_string(),
                ))
            }
        }
    }
}

/// Parse `.git/HEAD` content into `(branch_or_short_sha, is_detached)`.
pub fn parse_git_head_content(content: &str) -> (String, bool) {
    let trimmed = content.trim();
    if let Some(ref_target) = trimmed.strip_prefix("ref:") {
        let r = ref_target.trim();
        let short = r.strip_prefix("refs/heads/").unwrap_or(r).to_string();
        if !short.is_empty() {
            return (short, false);
        }
    }
    let short_sha: String = trimmed.chars().take(7).collect();
    if short_sha.is_empty() {
        ("HEAD".to_string(), true)
    } else {
        (short_sha, true)
    }
}

fn join_remote_path(base: &str, child: &str) -> String {
    let sep = if is_windows_path(base) && base.contains('\\') {
        '\\'
    } else {
        '/'
    };
    let trimmed = base.trim_end_matches(['/', '\\']);
    if trimmed.is_empty() {
        format!("/{child}")
    } else {
        format!("{trimmed}{sep}{child}")
    }
}

fn parent_remote_path(path: &str) -> Option<String> {
    let trimmed = path.trim();
    if trimmed.is_empty() || trimmed == "/" {
        return None;
    }
    let is_win = is_windows_path(trimmed);
    let sep = if is_win && trimmed.contains('\\') { '\\' } else { '/' };
    let mut cleaned = trimmed;
    while cleaned.len() > 1 && cleaned.ends_with(['/', '\\']) {
        if is_win && cleaned.len() == 3 && cleaned.as_bytes()[1] == b':' {
            return None;
        }
        cleaned = &cleaned[..cleaned.len() - 1];
    }
    if is_win && cleaned.len() <= 2 {
        return None;
    }
    let idx = cleaned.rfind(['/', '\\'])?;
    if idx == 0 {
        return Some("/".to_string());
    }
    if is_win && idx == 2 && cleaned.as_bytes()[1] == b':' {
        return Some(format!("{}{sep}", &cleaned[..2]));
    }
    Some(cleaned[..idx].to_string())
}

fn resolve_remote_path(base: &str, rel_or_abs: &str) -> String {
    let rel = rel_or_abs.trim();
    if rel.starts_with('/') || is_windows_path(rel) {
        return rel.to_string();
    }
    let is_win = is_windows_path(base);
    let sep = if is_win && base.contains('\\') { '\\' } else { '/' };
    let norm_base = base.replace('\\', "/");
    let norm_rel = rel.replace('\\', "/");
    let mut parts: Vec<String> = Vec::new();
    let mut prefix = String::new();
    let base_rest = if is_win && norm_base.len() >= 2 {
        prefix = norm_base[..2].to_string();
        norm_base[2..].trim_start_matches('/')
    } else if norm_base.starts_with('/') {
        prefix = "/".to_string();
        norm_base.trim_start_matches('/')
    } else {
        norm_base.as_str()
    };
    for seg in base_rest.split('/').chain(norm_rel.split('/')) {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other.to_string()),
        }
    }
    let joined = parts.join(&sep.to_string());
    if prefix == "/" {
        format!("/{joined}")
    } else if !prefix.is_empty() {
        format!("{prefix}{sep}{joined}")
    } else {
        joined
    }
}

#[derive(Deserialize)]
struct RexListDirEntry {
    name: String,
    #[serde(default)]
    file: bool,
}

#[derive(Deserialize)]
struct RexListDirResult {
    #[serde(default)]
    path: String,
    #[serde(default)]
    status: String,
    #[serde(default)]
    entries: Vec<RexListDirEntry>,
}

async fn rex_list_dir(
    client: &ControlClient,
    session_id: &str,
    block_id: &str,
    path: &str,
    files: bool,
    prefix: Option<&str>,
) -> Result<RexListDirResult> {
    let method = format!("{TERMINAL_CREATOR}.list_dir");
    let mut args = json!({
        "path": path,
        "files": files,
    });
    if let Some(p) = prefix {
        args["prefix"] = json!(p);
    }
    timeout(
        Duration::from_secs(8),
        client.call_as::<RexListDirResult>(
            &method,
            Some(json!({
                "session_id": session_id,
                "block_id": block_id,
                "args": args,
            })),
        ),
    )
    .await
    .map_err(|_| anyhow!("rex list_dir timed out"))?
}

async fn rex_download_small_text(
    client: &ControlClient,
    base_url: &str,
    session_id: &str,
    block_id: &str,
    path: &str,
) -> Result<String> {
    const MAX_GIT_META_BYTES: usize = 64 * 1024;
    let method = format!("{TERMINAL_CREATOR}.download_begin");
    let res: TicketResult = timeout(
        Duration::from_secs(8),
        client.call_as(
            &method,
            Some(json!({
                "session_id": session_id,
                "block_id": block_id,
                "args": {
                    "ref": format!("download:{}", uuid::Uuid::new_v4()),
                    "path": path,
                },
            })),
        ),
    )
    .await
    .map_err(|_| anyhow!("rex download_begin timed out"))??;

    let hello = encode_hello(&res.ticket)?;
    let ws = timeout(
        Duration::from_secs(8),
        connect_ws(base_url, "/api/data", BYTES_SUBPROTOCOL),
    )
    .await
    .map_err(|_| anyhow!("rex download ws connect timed out"))??;
    let (mut sink, mut stream) = ws.split();
    sink.send(Message::Binary(hello.into()))
        .await
        .context("send download HELLO")?;

    let bytes = timeout(Duration::from_secs(8), async {
        let mut welcomed = false;
        let mut out = Vec::new();
        while let Some(item) = stream.next().await {
            match item? {
                Message::Binary(data) => {
                    if !welcomed {
                        match decode_reply(&data) {
                            Some(DataReply::Welcome { .. }) => {
                                welcomed = true;
                                continue;
                            }
                            Some(DataReply::Reject { reason }) => {
                                return Err(anyhow!(
                                    "download rejected: {}",
                                    reject_reason_text(reason)
                                ));
                            }
                            None => continue,
                        }
                    }
                    if data.is_empty() {
                        break;
                    }
                    let take = (MAX_GIT_META_BYTES.saturating_sub(out.len())).min(data.len());
                    out.extend_from_slice(&data[..take]);
                    if out.len() >= MAX_GIT_META_BYTES {
                        break;
                    }
                }
                Message::Ping(d) => {
                    let _ = sink.send(Message::Pong(d)).await;
                }
                Message::Close(_) => break,
                _ => {}
            }
        }
        let _ = sink.close().await;
        Ok::<Vec<u8>, anyhow::Error>(out)
    })
    .await
    .map_err(|_| anyhow!("rex download stream timed out"))??;

    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// Probe Git repo & worktrees directly via Rex API revision 13 (`list_dir` + `download_begin`),
/// enabling branch/worktree discovery on `http(s)://` and `ws(s)://` Rex servers without SSH.
/// Reuses `rex_fs` (`RexFsPool`) when provided to avoid opening a fresh `/api/control` WebSocket
/// on every probe.
async fn list_worktrees_via_rex_api(
    base_url: &str,
    session_id: &str,
    block_id: &str,
    cwd: &str,
    rex_fs: Option<(&crate::rex::fs::RexFsPool, &str)>,
) -> Result<Option<GitRepoWorktrees>> {
    const REX_GIT_API_REVISION: u32 = 13;
    let (client, owned_client) = if let Some((pool, host_id)) = rex_fs {
        (pool.ensure_client(host_id, base_url, session_id).await?, false)
    } else {
        let (c, _ev_rx, _closed_rx) = timeout(
            Duration::from_secs(8),
            ControlClient::connect_with_revision(base_url, None, REX_GIT_API_REVISION),
        )
        .await
        .map_err(|_| anyhow!("connect Rex rev-11 control timed out"))??;
        timeout(
            Duration::from_secs(8),
            c.call("session.attach", Some(json!({ "session_id": session_id }))),
        )
        .await
        .map_err(|_| anyhow!("session.attach timed out"))??;
        (c, true)
    };

    let res = async {
        let first = rex_list_dir(&client, session_id, block_id, cwd, true, Some(".git")).await?;
        if first.status != "ok" {
            return Ok(None);
        }
        let mut cur_dir = if first.path.trim().is_empty() {
            cwd.trim().to_string()
        } else {
            first.path
        };
        let mut entries = first.entries;

        let mut common_git_dir: Option<String> = None;
        let mut main_wt_path: Option<String> = None;

        for depth in 0..16 {
            if depth > 0 {
                let Some(parent) = parent_remote_path(&cur_dir) else {
                    break;
                };
                cur_dir = parent;
                let listed =
                    rex_list_dir(&client, session_id, block_id, &cur_dir, true, Some(".git")).await;
                match listed {
                    Ok(r) if r.status == "ok" => {
                        if !r.path.trim().is_empty() {
                            cur_dir = r.path;
                        }
                        entries = r.entries;
                    }
                    _ => break,
                }
            }

            if let Some(git_entry) = entries.iter().find(|e| e.name == ".git") {
                if !git_entry.file {
                    main_wt_path = Some(cur_dir.clone());
                    common_git_dir = Some(join_remote_path(&cur_dir, ".git"));
                    break;
                } else {
                    // Linked worktree (`.git` file pointing to `gitdir: ...`)
                    let dotgit_path = join_remote_path(&cur_dir, ".git");
                    if let Ok(content) =
                        rex_download_small_text(&client, base_url, session_id, block_id, &dotgit_path)
                            .await
                    {
                        if let Some(gd_raw) = content
                            .lines()
                            .find_map(|l| l.trim().strip_prefix("gitdir:"))
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        {
                            let wt_git_dir = resolve_remote_path(&cur_dir, gd_raw);
                            let commondir_path = join_remote_path(&wt_git_dir, "commondir");
                            let common = match rex_download_small_text(
                                &client,
                                base_url,
                                session_id,
                                block_id,
                                &commondir_path,
                            )
                            .await
                            {
                                Ok(cd) if !cd.trim().is_empty() => {
                                    resolve_remote_path(&wt_git_dir, cd.trim())
                                }
                                _ => wt_git_dir.clone(),
                            };
                            if path_basename(&common) == ".git" {
                                main_wt_path = parent_remote_path(&common);
                            }
                            common_git_dir = Some(common);
                            break;
                        }
                    }
                }
            }
        }

        let Some(common_git_dir) = common_git_dir else {
            return Ok(None);
        };

        let mut worktrees: Vec<GitWorktree> = Vec::new();
        if let Some(ref main_path) = main_wt_path {
            let head_path = join_remote_path(&common_git_dir, "HEAD");
            let head_txt =
                rex_download_small_text(&client, base_url, session_id, block_id, &head_path)
                    .await
                    .unwrap_or_default();
            let (branch, is_detached) = parse_git_head_content(&head_txt);
            worktrees.push(GitWorktree {
                path: main_path.clone(),
                dir_name: path_basename(main_path),
                branch,
                is_main: true,
                is_detached,
            });
        }

        let wt_meta_root = join_remote_path(&common_git_dir, "worktrees");
        if let Ok(wt_list) =
            rex_list_dir(&client, session_id, block_id, &wt_meta_root, false, None).await
        {
            if wt_list.status == "ok" {
                let mut subdirs: Vec<String> = wt_list
                    .entries
                    .into_iter()
                    .filter(|e| !e.file && !e.name.is_empty())
                    .map(|e| e.name)
                    .collect();
                subdirs.sort();
                for name in subdirs {
                    let meta_dir = join_remote_path(&wt_meta_root, &name);
                    let gitdir_file = join_remote_path(&meta_dir, "gitdir");
                    let Ok(gitdir_txt) = rex_download_small_text(
                        &client,
                        base_url,
                        session_id,
                        block_id,
                        &gitdir_file,
                    )
                    .await
                    else {
                        continue;
                    };
                    let gd = gitdir_txt.trim();
                    let wt_path = gd
                        .strip_suffix("/.git")
                        .or_else(|| gd.strip_suffix("\\.git"))
                        .unwrap_or(gd)
                        .trim();
                    if wt_path.is_empty() {
                        continue;
                    }
                    let head_file = join_remote_path(&meta_dir, "HEAD");
                    let head_txt = rex_download_small_text(
                        &client,
                        base_url,
                        session_id,
                        block_id,
                        &head_file,
                    )
                    .await
                    .unwrap_or_default();
                    let (branch, is_detached) = parse_git_head_content(&head_txt);
                    worktrees.push(GitWorktree {
                        path: wt_path.to_string(),
                        dir_name: path_basename(wt_path),
                        branch,
                        is_main: false,
                        is_detached,
                    });
                }
            }
        }

        if worktrees.is_empty() {
            return Ok(None);
        }
        let repo_root = main_wt_path.unwrap_or_else(|| common_git_dir.clone());
        let repo_name = path_basename(&repo_root);
        Ok(Some(GitRepoWorktrees {
            repo_root,
            repo_name,
            worktrees,
        }))
    }
    .await;

    if owned_client {
        client.close();
    }
    res
}

/// Probe Git repo & branch via `herdr-core`'s built-in `file.read` RPC for non-SSH
/// `http(s)://` / `ws(s)://` `herdr-core` hosts (local and `ssh://` `herdr-core` hosts
/// already use `Local` / `Ssh` `git worktree list --porcelain` directly).
pub async fn list_worktrees_via_herdr_client(
    client: &crate::herdr::client::HerdrClient,
    cwd: &str,
) -> Result<Option<GitRepoWorktrees>> {
    let mut cur_dir = cwd.trim().to_string();
    if cur_dir.is_empty() {
        return Ok(None);
    }

    for depth in 0..16 {
        if depth > 0 {
            let Some(parent) = parent_remote_path(&cur_dir) else {
                break;
            };
            cur_dir = parent;
        }

        // Case 1: main worktree (`.git/HEAD` is a regular file)
        let head_candidate = join_remote_path(&cur_dir, ".git/HEAD");
        if let Ok(head_txt) =
            timeout(Duration::from_secs(5), client.read_file(&head_candidate)).await?
        {
            if !head_txt.trim().is_empty() {
                let (branch, is_detached) = parse_git_head_content(&head_txt);
                let repo_root = cur_dir.clone();
                let repo_name = path_basename(&repo_root);
                return Ok(Some(GitRepoWorktrees {
                    repo_root: repo_root.clone(),
                    repo_name,
                    worktrees: vec![GitWorktree {
                        path: repo_root.clone(),
                        dir_name: path_basename(&repo_root),
                        branch,
                        is_main: true,
                        is_detached,
                    }],
                }));
            }
        }

        // Case 2: linked worktree (`.git` is a regular file containing `gitdir: ...`)
        let dotgit_file = join_remote_path(&cur_dir, ".git");
        if let Ok(dotgit_txt) =
            timeout(Duration::from_secs(5), client.read_file(&dotgit_file)).await?
        {
            if let Some(gd_raw) = dotgit_txt
                .lines()
                .find_map(|l| l.trim().strip_prefix("gitdir:"))
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let wt_git_dir = resolve_remote_path(&cur_dir, gd_raw);
                let wt_head_path = join_remote_path(&wt_git_dir, "HEAD");
                let wt_head_txt = timeout(Duration::from_secs(5), client.read_file(&wt_head_path))
                    .await
                    .ok()
                    .and_then(|r| r.ok())
                    .unwrap_or_default();
                let (wt_branch, wt_detached) = parse_git_head_content(&wt_head_txt);

                let commondir_path = join_remote_path(&wt_git_dir, "commondir");
                let common_git_dir =
                    timeout(Duration::from_secs(5), client.read_file(&commondir_path))
                        .await
                        .ok()
                        .and_then(|r| r.ok())
                        .filter(|s| !s.trim().is_empty())
                        .map(|cd| resolve_remote_path(&wt_git_dir, cd.trim()))
                        .unwrap_or_else(|| wt_git_dir.clone());

                let mut worktrees = Vec::new();
                let mut repo_root = cur_dir.clone();
                if path_basename(&common_git_dir) == ".git" {
                    if let Some(main_path) = parent_remote_path(&common_git_dir) {
                        repo_root = main_path.clone();
                        let main_head_path = join_remote_path(&common_git_dir, "HEAD");
                        let main_head_txt =
                            timeout(Duration::from_secs(5), client.read_file(&main_head_path))
                                .await
                                .ok()
                                .and_then(|r| r.ok())
                                .unwrap_or_default();
                        let (main_branch, main_detached) = parse_git_head_content(&main_head_txt);
                        worktrees.push(GitWorktree {
                            path: main_path.clone(),
                            dir_name: path_basename(&main_path),
                            branch: main_branch,
                            is_main: true,
                            is_detached: main_detached,
                        });
                    }
                }
                worktrees.push(GitWorktree {
                    path: cur_dir.clone(),
                    dir_name: path_basename(&cur_dir),
                    branch: wt_branch,
                    is_main: worktrees.is_empty(),
                    is_detached: wt_detached,
                });
                let repo_name = path_basename(&repo_root);
                return Ok(Some(GitRepoWorktrees {
                    repo_root,
                    repo_name,
                    worktrees,
                }));
            }
        }
    }

    Ok(None)
}

/// Query `git worktree list --porcelain` for `cwd`. Returns `Ok(None)` if `cwd` is not a git repo.
pub async fn list_worktrees(target: &HostGitTarget, cwd: &str) -> Result<Option<GitRepoWorktrees>> {
    list_worktrees_with_rex_pool(target, cwd, None).await
}

/// Same as [`list_worktrees`], optionally reusing a pooled rev-13 [`crate::rex::fs::RexFsPool`]
/// connection for `HostGitTarget::RexApi` targets.
pub async fn list_worktrees_with_rex_pool(
    target: &HostGitTarget,
    cwd: &str,
    rex_fs: Option<(&crate::rex::fs::RexFsPool, &str)>,
) -> Result<Option<GitRepoWorktrees>> {
    if cwd.trim().is_empty() || matches!(target, HostGitTarget::Unsupported) {
        return Ok(None);
    }
    if let HostGitTarget::RexApi {
        base_url,
        session_id,
        block_id,
    } = target
    {
        return list_worktrees_via_rex_api(base_url, session_id, block_id, cwd, rex_fs).await;
    }
    let (ok, stdout, _stderr) = run_git_command(target, cwd, &["worktree", "list", "--porcelain"]).await?;
    if !ok {
        return Ok(None);
    }
    Ok(parse_worktree_porcelain(&stdout))
}

/// Create a new git worktree at `target_path` for `branch` (creates branch with `-b` if new,
/// or checks out an existing local branch if it already exists).
pub async fn create_worktree(
    target: &HostGitTarget,
    repo_root: &str,
    branch: &str,
    target_path: &str,
) -> Result<()> {
    let branch = branch.trim();
    let target_path = target_path.trim();
    if branch.is_empty() {
        return Err(anyhow!("Branch name cannot be empty"));
    }
    if target_path.is_empty() {
        return Err(anyhow!("Worktree path cannot be empty"));
    }
    let ref_name = format!("refs/heads/{branch}");
    let (branch_exists, _, _) =
        run_git_command(target, repo_root, &["show-ref", "--verify", "--quiet", &ref_name])
            .await
            .unwrap_or((false, String::new(), String::new()));

    let (ok, _stdout, stderr) = if branch_exists {
        run_git_command(target, repo_root, &["worktree", "add", target_path, branch]).await?
    } else {
        run_git_command(
            target,
            repo_root,
            &["worktree", "add", "-b", branch, target_path],
        )
        .await?
    };

    if ok {
        Ok(())
    } else {
        let msg = stderr.trim();
        Err(anyhow!(if msg.is_empty() {
            "git worktree add failed".to_string()
        } else {
            msg.to_string()
        }))
    }
}

/// Remove a linked git worktree at `worktree_path`.
pub async fn remove_worktree(
    target: &HostGitTarget,
    repo_root: &str,
    worktree_path: &str,
    force: bool,
) -> Result<()> {
    let worktree_path = worktree_path.trim();
    if worktree_path.is_empty() {
        return Err(anyhow!("Worktree path cannot be empty"));
    }
    if normalize_path_key(worktree_path) == normalize_path_key(repo_root) {
        return Err(anyhow!("Cannot remove the primary repository worktree"));
    }
    let args: Vec<&str> = if force {
        vec!["worktree", "remove", "--force", worktree_path]
    } else {
        vec!["worktree", "remove", worktree_path]
    };
    let (ok, _stdout, stderr) = run_git_command(target, repo_root, &args).await?;
    if ok {
        Ok(())
    } else {
        let msg = stderr.trim();
        Err(anyhow!(if msg.is_empty() {
            "git worktree remove failed".to_string()
        } else {
            msg.to_string()
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_git_worktree_porcelain_and_matches_nested_cwds() {
        let sample = "\
worktree /Users/zfu/proj/Retty
HEAD 865e90e01234567890abcdef1234567890abcdef
branch refs/heads/main

worktree /Users/zfu/proj/Retty/.worktrees/feat-search
HEAD 11223344556677889900aabbccddeeff00112233
branch refs/heads/feat/search

worktree /Users/zfu/proj/Retty-detached
HEAD abcdef1234567890abcdef1234567890abcdef12
detached
";
        let repo = parse_worktree_porcelain(sample).expect("parse worktrees");
        assert_eq!(repo.repo_root, "/Users/zfu/proj/Retty");
        assert!(
            matches!(repo.repo_name.as_str(), "Retty" | "Retty-desktop"),
            "unexpected repo_name: {}",
            repo.repo_name
        );
        assert_eq!(repo.worktrees.len(), 3);
        assert!(repo.worktrees[0].is_main);
        assert_eq!(repo.worktrees[0].branch, "main");
        assert!(!repo.worktrees[1].is_main);
        assert_eq!(repo.worktrees[1].dir_name, "feat-search");
        assert_eq!(repo.worktrees[1].branch, "feat/search");
        assert!(repo.worktrees[2].is_detached);
        assert_eq!(repo.worktrees[2].branch, "abcdef1");

        // Nested worktree inside main repo matches the deeper worktree, not main
        let m_nested = match_worktree_for_cwd(&repo, "/Users/zfu/proj/Retty/.worktrees/feat-search/src")
            .expect("match nested");
        assert_eq!(m_nested.branch, "feat/search");

        let m_main = match_worktree_for_cwd(&repo, "/Users/zfu/proj/Retty/src/ui").expect("match main");
        assert_eq!(m_main.branch, "main");

        // Unrelated prefix `/Users/zfu/proj/Retty2` must not match `/Users/zfu/proj/Retty`
        assert!(match_worktree_for_cwd(&repo, "/Users/zfu/proj/Retty2").is_none());
    }

    #[test]
    fn suggests_sibling_worktree_paths_for_unix_and_windows() {
        assert_eq!(
            suggest_worktree_path("/Users/zfu/proj/Retty", "feat/worktree"),
            "/Users/zfu/proj/Retty-feat-worktree"
        );
        assert_eq!(
            suggest_worktree_path("D:\\dev\\Retty", "fix/win-bug"),
            "D:\\dev\\Retty-fix-win-bug"
        );
    }

    #[test]
    fn parses_git_head_and_resolves_remote_paths() {
        assert_eq!(
            parse_git_head_content("ref: refs/heads/main\n"),
            ("main".to_string(), false)
        );
        assert_eq!(
            parse_git_head_content("ref: refs/heads/feat/worktree\r\n"),
            ("feat/worktree".to_string(), false)
        );
        assert_eq!(
            parse_git_head_content("865e90e01234567890abcdef\n"),
            ("865e90e".to_string(), true)
        );
        assert_eq!(
            parent_remote_path("/local/mnt/workspace2/sources/repo"),
            Some("/local/mnt/workspace2/sources".to_string())
        );
        assert_eq!(parent_remote_path("/local"), Some("/".to_string()));
        assert_eq!(parent_remote_path("/"), None);
        assert_eq!(
            parent_remote_path("D:\\dev\\Retty"),
            Some("D:\\dev".to_string())
        );
        assert_eq!(
            parent_remote_path("D:\\dev"),
            Some("D:\\".to_string())
        );
        assert_eq!(parent_remote_path("D:\\"), None);
        assert_eq!(
            resolve_remote_path("/repo/.git/worktrees/wt1", "../.."),
            "/repo/.git"
        );
        assert_eq!(
            resolve_remote_path("D:\\dev\\Retty\\.git\\worktrees\\wt1", "../.."),
            "D:\\dev\\Retty\\.git"
        );
    }

    #[test]
    fn live_local_git_lists_current_repo_worktree() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let cwd = env!("CARGO_MANIFEST_DIR");
        let repo = rt
            .block_on(list_worktrees(&HostGitTarget::Local, cwd))
            .expect("list_worktrees ok")
            .expect("Retty repo detected");
        assert!(
            matches!(repo.repo_name.as_str(), "Retty" | "Retty-desktop"),
            "unexpected repo_name: {}",
            repo.repo_name
        );
        assert!(!repo.worktrees.is_empty());
        assert!(match_worktree_for_cwd(&repo, cwd).is_some());
    }

    #[test]
    #[ignore]
    fn live_rex_api_git_probe_env() {
        let url = std::env::var("RETTY_TEST_REX_URL").expect("RETTY_TEST_REX_URL");
        let sid = std::env::var("RETTY_TEST_REX_SESSION").expect("RETTY_TEST_REX_SESSION");
        let bid = std::env::var("RETTY_TEST_REX_BLOCK").expect("RETTY_TEST_REX_BLOCK");
        let cwd = std::env::var("RETTY_TEST_REX_CWD").expect("RETTY_TEST_REX_CWD");
        let rt = tokio::runtime::Runtime::new().unwrap();
        let target = HostGitTarget::RexApi {
            base_url: url,
            session_id: sid,
            block_id: bid,
        };
        let repo = rt
            .block_on(list_worktrees(&target, &cwd))
            .expect("list_worktrees RexApi ok")
            .expect("git repo detected via RexApi");
        println!("REX_API_REPO: {repo:?}");
        assert!(!repo.worktrees.is_empty());
    }
}
