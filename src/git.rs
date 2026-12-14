use crate::config::HostConfig;
use anyhow::{anyhow, Context, Result};
use std::process::Stdio;
use tokio::process::Command;
use tokio::time::{timeout, Duration};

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
    Unsupported,
}

impl HostGitTarget {
    pub fn from_host(cfg: &HostConfig) -> Self {
        let url = cfg.transport_url();
        let trimmed = url.trim();
        if trimmed.is_empty()
            || trimmed.starts_with("local://")
            || trimmed.starts_with("herdr-local://")
            || cfg.is_local_rex()
            || cfg.is_local_herdr_core()
        {
            return Self::Local;
        }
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

            cmd.arg("--")
                .arg(&ssh_target)
                .arg(remote_cmd)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true);
            let out = timeout(Duration::from_secs(12), cmd.output())
                .await
                .context("remote git command timed out")?
                .with_context(|| format!("spawning ssh git to {ssh_target}"))?;
            Ok((
                out.status.success(),
                String::from_utf8_lossy(&out.stdout).to_string(),
                String::from_utf8_lossy(&out.stderr).to_string(),
            ))
        }
    }
}

/// Query `git worktree list --porcelain` for `cwd`. Returns `Ok(None)` if `cwd` is not a git repo.
pub async fn list_worktrees(target: &HostGitTarget, cwd: &str) -> Result<Option<GitRepoWorktrees>> {
    if cwd.trim().is_empty() || matches!(target, HostGitTarget::Unsupported) {
        return Ok(None);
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
        assert_eq!(repo.repo_name, "Retty");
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
    fn live_local_git_lists_current_repo_worktree() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let cwd = env!("CARGO_MANIFEST_DIR");
        let repo = rt
            .block_on(list_worktrees(&HostGitTarget::Local, cwd))
            .expect("list_worktrees ok")
            .expect("Retty repo detected");
        assert_eq!(repo.repo_name, "Retty");
        assert!(!repo.worktrees.is_empty());
        assert!(match_worktree_for_cwd(&repo, cwd).is_some());
    }
}
