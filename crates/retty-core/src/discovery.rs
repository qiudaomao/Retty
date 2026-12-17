use crate::config::{chain_jump_hosts, normalize_jump_host, HostBackend};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

/// A remote host discovered from a connected Rex server, a connected `herdr-core` daemon
/// (`machine.list` / remote `~/.ssh/config`), or the local `~/.ssh/config`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiscoveredRemote {
    pub id: String,
    pub label: String,
    pub url: String,
    pub backend: HostBackend,
    pub jump_host: Option<String>,
    pub source_label: String,
    pub detail: String,
    /// True when discovered from SSH config (user can add it as either Rex or herdr-core).
    pub supports_both_backends: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SshConfigEntry {
    pub alias: String,
    pub hostname: Option<String>,
    pub user: Option<String>,
    pub port: Option<u16>,
    pub proxy_jump: Option<String>,
}

impl SshConfigEntry {
    /// Concrete `ssh://[user@]host[:port]` target usable from a *different* machine (e.g. when
    /// jumping through a remote bastion whose `~/.ssh/config` isn't present locally).
    pub fn resolved_ssh_url(&self) -> String {
        let host = self.hostname.as_deref().unwrap_or(&self.alias);
        let host_fmt = if host.contains(':') && !host.starts_with('[') {
            format!("[{host}]")
        } else {
            host.to_string()
        };
        let user_prefix = self
            .user
            .as_deref()
            .filter(|u| !u.is_empty())
            .map(|u| format!("{u}@"))
            .unwrap_or_default();
        let port_suffix = self
            .port
            .filter(|&p| p != 22)
            .map(|p| format!(":{p}"))
            .unwrap_or_default();
        format!("ssh://{user_prefix}{host_fmt}{port_suffix}")
    }
}

/// Parse OpenSSH `ssh_config` text into concrete host entries (skipping wildcards like `*`).
pub fn parse_ssh_config_text(text: &str) -> Vec<SshConfigEntry> {
    let mut entries: Vec<SshConfigEntry> = Vec::new();
    let mut active_indices: Vec<usize> = Vec::new();

    for raw_line in text.lines() {
        let line = strip_ssh_comment(raw_line).trim();
        if line.is_empty() {
            continue;
        }
        let Some((key, val)) = split_ssh_kv(line) else {
            continue;
        };
        let key_lower = key.to_ascii_lowercase();
        match key_lower.as_str() {
            "host" => {
                active_indices.clear();
                for token in val.split_whitespace() {
                    let pat = token.trim_matches('"');
                    if pat.is_empty()
                        || pat.contains('*')
                        || pat.contains('?')
                        || pat.starts_with('!')
                        || pat.eq_ignore_ascii_case("localhost")
                        || pat == "127.0.0.1"
                        || pat == "::1"
                    {
                        continue;
                    }
                    if let Some(existing) = entries.iter().position(|e| e.alias == pat) {
                        active_indices.push(existing);
                    } else {
                        let idx = entries.len();
                        entries.push(SshConfigEntry {
                            alias: pat.to_string(),
                            hostname: None,
                            user: None,
                            port: None,
                            proxy_jump: None,
                        });
                        active_indices.push(idx);
                    }
                }
            }
            "match" => {
                active_indices.clear();
            }
            "hostname" => {
                let v = unquote(val);
                for &idx in &active_indices {
                    if entries[idx].hostname.is_none() && !v.is_empty() {
                        entries[idx].hostname = Some(v.to_string());
                    }
                }
            }
            "user" => {
                let v = unquote(val);
                for &idx in &active_indices {
                    if entries[idx].user.is_none() && !v.is_empty() {
                        entries[idx].user = Some(v.to_string());
                    }
                }
            }
            "port" => {
                if let Ok(p) = unquote(val).parse::<u16>() {
                    for &idx in &active_indices {
                        if entries[idx].port.is_none() {
                            entries[idx].port = Some(p);
                        }
                    }
                }
            }
            "proxyjump" => {
                let v = unquote(val);
                if !v.eq_ignore_ascii_case("none") {
                    if let Ok(Some(norm)) = normalize_jump_host(v) {
                        for &idx in &active_indices {
                            if entries[idx].proxy_jump.is_none() {
                                entries[idx].proxy_jump = Some(norm.clone());
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }

    entries
}

/// Read local `~/.ssh/config` (following one level of `Include` directives) into `DiscoveredRemote`s.
pub fn discover_local_ssh_config() -> Vec<DiscoveredRemote> {
    let Some(home) = dirs::home_dir() else {
        return Vec::new();
    };
    let ssh_dir = home.join(".ssh");
    let main_cfg = ssh_dir.join("config");
    let Ok(main_text) = fs::read_to_string(&main_cfg) else {
        return Vec::new();
    };

    let mut combined = String::new();
    for line in main_text.lines() {
        let trimmed = strip_ssh_comment(line).trim();
        if let Some((k, v)) = split_ssh_kv(trimmed) {
            if k.eq_ignore_ascii_case("include") {
                for pat in v.split_whitespace() {
                    for inc_path in expand_ssh_include(pat, &home, &ssh_dir) {
                        if let Ok(inc_text) = fs::read_to_string(&inc_path) {
                            combined.push_str(&inc_text);
                            combined.push('\n');
                        }
                    }
                }
                continue;
            }
        }
        combined.push_str(line);
        combined.push('\n');
    }

    let entries = parse_ssh_config_text(&combined);
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for entry in entries {
        if !seen.insert(entry.alias.clone()) {
            continue;
        }
        let detail = match (&entry.user, &entry.hostname) {
            (Some(u), Some(h)) => format!("{u}@{h}"),
            (None, Some(h)) => h.clone(),
            _ => "~/.ssh/config".to_string(),
        };
        out.push(DiscoveredRemote {
            id: format!("sshcfg-local-{}", entry.alias),
            label: entry.alias.clone(),
            url: format!("ssh://{}", entry.alias),
            backend: HostBackend::Rex,
            jump_host: entry.proxy_jump,
            source_label: "~/.ssh/config".to_string(),
            detail,
            supports_both_backends: true,
        });
    }
    out
}

/// Convert a remote host's `~/.ssh/config` text into `DiscoveredRemote`s chained through `source_hop`.
pub fn discovered_from_remote_ssh_config(
    text: &str,
    source_host_id: &str,
    source_label: &str,
    source_hop: Option<&str>,
    default_backend: HostBackend,
) -> Vec<DiscoveredRemote> {
    let entries = parse_ssh_config_text(text);
    let mut out = Vec::new();
    for entry in entries {
        let url = entry.resolved_ssh_url();
        let jump = chain_jump_hosts(source_hop, entry.proxy_jump.as_deref());
        let detail = match (&entry.user, &entry.hostname) {
            (Some(u), Some(h)) => format!("{u}@{h}"),
            (None, Some(h)) => h.clone(),
            _ => "remote ~/.ssh/config".to_string(),
        };
        out.push(DiscoveredRemote {
            id: format!("sshcfg-{source_host_id}-{}", entry.alias),
            label: entry.alias.clone(),
            url,
            backend: default_backend,
            jump_host: jump,
            source_label: format!("{source_label} (~/.ssh/config)"),
            detail,
            supports_both_backends: true,
        });
    }
    out
}

fn expand_ssh_include(pattern: &str, home: &Path, ssh_dir: &Path) -> Vec<PathBuf> {
    let expanded = if let Some(rest) = pattern.strip_prefix("~/") {
        home.join(rest)
    } else {
        let p = PathBuf::from(pattern);
        if p.is_absolute() {
            p
        } else {
            ssh_dir.join(p)
        }
    };
    let s = expanded.to_string_lossy();
    if let Some((dir_part, file_pat)) = s.rsplit_once(std::path::MAIN_SEPARATOR) {
        if file_pat.contains('*') {
            let mut out = Vec::new();
            if let Ok(rd) = fs::read_dir(dir_part) {
                for ent in rd.flatten() {
                    let p = ent.path();
                    if p.is_file() {
                        out.push(p);
                    }
                }
            }
            out.sort();
            return out;
        }
    }
    if expanded.is_file() {
        vec![expanded]
    } else {
        Vec::new()
    }
}

fn strip_ssh_comment(line: &str) -> &str {
    let mut in_quotes = false;
    for (idx, ch) in line.char_indices() {
        match ch {
            '"' => in_quotes = !in_quotes,
            '#' if !in_quotes => return &line[..idx],
            _ => {}
        }
    }
    line
}

fn split_ssh_kv(line: &str) -> Option<(&str, &str)> {
    let mut split_at = None;
    for (idx, ch) in line.char_indices() {
        if ch.is_whitespace() || ch == '=' {
            split_at = Some(idx);
            break;
        }
    }
    let idx = split_at?;
    let key = line[..idx].trim();
    let val = line[idx..].trim_start_matches(|c: char| c.is_whitespace() || c == '=').trim();
    if key.is_empty() || val.is_empty() {
        None
    } else {
        Some((key, val))
    }
}

fn unquote(s: &str) -> &str {
    s.trim().trim_matches('"')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ssh_config_entries_and_chains_remote_proxy_jump() {
        let sample = r#"
            # Global defaults
            Host *
                ServerAliveInterval 60

            Host bastion
                HostName 203.0.113.10
                User ops
                Port 2222

            Host gpu-node
                HostName 10.0.1.50
                User ml
                ProxyJump bastion
        "#;
        let entries = parse_ssh_config_text(sample);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].alias, "bastion");
        assert_eq!(entries[0].resolved_ssh_url(), "ssh://ops@203.0.113.10:2222");
        assert_eq!(entries[0].proxy_jump, None);

        assert_eq!(entries[1].alias, "gpu-node");
        assert_eq!(entries[1].resolved_ssh_url(), "ssh://ml@10.0.1.50");
        assert_eq!(entries[1].proxy_jump.as_deref(), Some("bastion"));

        // Discovering from a remote jump host chains its hop ahead of internal ProxyJump
        let discovered = discovered_from_remote_ssh_config(
            sample,
            "h-edge",
            "edge",
            Some("edge.corp"),
            HostBackend::HerdrCore,
        );
        assert_eq!(discovered[0].jump_host.as_deref(), Some("edge.corp"));
        assert_eq!(discovered[1].jump_host.as_deref(), Some("edge.corp,bastion"));
    }
}
