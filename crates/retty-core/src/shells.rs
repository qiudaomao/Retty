//! Local and remote Shell / WSL profile discovery for both Rex and `herdr-core` hosts.
//! Supports:
//! - Local probing (Windows: pwsh, powershell.exe, cmd.exe, Git Bash, `wsl.exe -l -q`;
//!   macOS/Linux: `/etc/shells` + zsh/bash/fish/nu/sh).
//! - Remote `herdr-core` probing over the existing `HerdrClient` via `machine.exec` (zero extra SSH).
//! - Remote SSH Rex probing reusing Retty's SSH ControlMaster / askpass configuration.
//! - Remote HTTP(S) Rex probing via `server.status` OS detection + `list_dir` path verification.

use crate::herdr::client::HerdrClient;
use crate::rex::control::ControlClient;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::path::PathBuf;
#[cfg(target_os = "windows")]
use std::process::Stdio;
use tokio::process::Command;
use tokio::time::Duration;
#[cfg(target_os = "windows")]
use tokio::time::timeout;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RemoteOs {
    Windows,
    MacOs,
    Linux,
    #[default]
    Unknown,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ShellKind {
    PowerShell,
    Cmd,
    Wsl,
    GitBash,
    Zsh,
    Bash,
    Fish,
    Nushell,
    Sh,
    #[default]
    Other,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShellProfile {
    /// Stable profile identifier (e.g. `"pwsh"`, `"cmd"`, `"wsl"`, `"wsl:Ubuntu"`, `"zsh"`).
    pub id: String,
    /// Human-readable label shown in the picker menu (e.g. `"Command Prompt (cmd.exe)"`, `"WSL · Ubuntu"`).
    pub label: String,
    pub kind: ShellKind,
    /// Executable passed as Rex `options.shell` when no custom args are needed (empty => use `argv` directly).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shell: Option<String>,
    /// Full argv used by `herdr-core` (`terminal.run { argv }`) and Rex (`options: { shell: "none", command: argv }`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub argv: Vec<String>,
}

impl ShellProfile {
    /// Short badge text for compact UI menus / pills.
    pub fn short_tag(&self) -> &'static str {
        match self.kind {
            ShellKind::PowerShell => "ps",
            ShellKind::Cmd => "cmd",
            ShellKind::Wsl => "wsl",
            ShellKind::GitBash => "git",
            ShellKind::Zsh => "zsh",
            ShellKind::Bash => "bash",
            ShellKind::Fish => "fish",
            ShellKind::Nushell => "nu",
            ShellKind::Sh => "sh",
            ShellKind::Other => "sh",
        }
    }

    /// Populate Rex `com.superlogical.terminal.shell` block `options` JSON object with this profile.
    pub fn apply_to_rex_options(&self, opts: &mut serde_json::Map<String, Value>) {
        if self.argv.len() > 1 || matches!(self.kind, ShellKind::Wsl | ShellKind::Cmd) {
            if !self.argv.is_empty() {
                opts.insert("shell".to_string(), Value::String("none".to_string()));
                opts.insert(
                    "command".to_string(),
                    Value::Array(self.argv.iter().cloned().map(Value::String).collect()),
                );
                return;
            }
        }
        if let Some(ref sh) = self.shell {
            opts.insert("shell".to_string(), Value::String(sh.clone()));
        } else if !self.argv.is_empty() {
            opts.insert("shell".to_string(), Value::String("none".to_string()));
            opts.insert(
                "command".to_string(),
                Value::Array(self.argv.iter().cloned().map(Value::String).collect()),
            );
        }
    }

    /// Return `argv` suitable for `herdr-core`'s `terminal.run { argv }`.
    pub fn herdr_argv(&self) -> Vec<String> {
        if !self.argv.is_empty() {
            return self.argv.clone();
        }
        if let Some(ref sh) = self.shell {
            return vec![sh.clone()];
        }
        Vec::new()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostShellCatalog {
    pub os: RemoteOs,
    pub profiles: Vec<ShellProfile>,
    pub probed: bool,
}

impl HostShellCatalog {
    pub fn find(&self, profile_id: &str) -> Option<&ShellProfile> {
        self.profiles.iter().find(|p| p.id == profile_id)
    }

    pub fn fallback_for_os(os: RemoteOs) -> Self {
        let profiles = match os {
            RemoteOs::Windows => default_windows_profiles(true, true, false, &[]),
            RemoteOs::MacOs => vec![
                ShellProfile {
                    id: "zsh".into(),
                    label: "Zsh".into(),
                    kind: ShellKind::Zsh,
                    shell: Some("/bin/zsh".into()),
                    argv: vec!["/bin/zsh".into(), "-l".into()],
                },
                ShellProfile {
                    id: "bash".into(),
                    label: "Bash".into(),
                    kind: ShellKind::Bash,
                    shell: Some("/bin/bash".into()),
                    argv: vec!["/bin/bash".into(), "-l".into()],
                },
            ],
            RemoteOs::Linux => vec![
                ShellProfile {
                    id: "bash".into(),
                    label: "Bash".into(),
                    kind: ShellKind::Bash,
                    shell: Some("/bin/bash".into()),
                    argv: vec!["/bin/bash".into(), "-l".into()],
                },
                ShellProfile {
                    id: "zsh".into(),
                    label: "Zsh".into(),
                    kind: ShellKind::Zsh,
                    shell: Some("/bin/zsh".into()),
                    argv: vec!["/bin/zsh".into(), "-l".into()],
                },
            ],
            RemoteOs::Unknown => Vec::new(),
        };
        Self {
            os,
            profiles,
            probed: false,
        }
    }
}

fn default_windows_profiles(
    has_pwsh: bool,
    has_wsl: bool,
    has_git_bash: bool,
    wsl_distros: &[String],
) -> Vec<ShellProfile> {
    let mut out = Vec::new();
    if has_pwsh {
        out.push(ShellProfile {
            id: "pwsh".into(),
            label: "PowerShell 7 (pwsh)".into(),
            kind: ShellKind::PowerShell,
            shell: Some("pwsh.exe".into()),
            argv: vec!["pwsh.exe".into(), "-NoLogo".into()],
        });
    }
    out.push(ShellProfile {
        id: "powershell".into(),
        label: "Windows PowerShell".into(),
        kind: ShellKind::PowerShell,
        shell: Some("powershell.exe".into()),
        argv: vec!["powershell.exe".into(), "-NoLogo".into()],
    });
    out.push(ShellProfile {
        id: "cmd".into(),
        label: "Command Prompt (cmd.exe)".into(),
        kind: ShellKind::Cmd,
        shell: Some("cmd.exe".into()),
        argv: vec!["cmd.exe".into()],
    });
    if has_git_bash {
        out.push(ShellProfile {
            id: "git-bash".into(),
            label: "Git Bash".into(),
            kind: ShellKind::GitBash,
            shell: None,
            argv: vec![
                r"C:\Program Files\Git\bin\bash.exe".into(),
                "--login".into(),
                "-i".into(),
            ],
        });
    }
    if has_wsl {
        if wsl_distros.is_empty() {
            out.push(ShellProfile {
                id: "wsl".into(),
                label: "WSL (Default)".into(),
                kind: ShellKind::Wsl,
                shell: None,
                argv: vec!["wsl.exe".into()],
            });
        } else {
            out.push(ShellProfile {
                id: "wsl".into(),
                label: "WSL (Default)".into(),
                kind: ShellKind::Wsl,
                shell: None,
                argv: vec!["wsl.exe".into()],
            });
            for distro in wsl_distros {
                out.push(ShellProfile {
                    id: format!("wsl:{distro}"),
                    label: format!("WSL · {distro}"),
                    kind: ShellKind::Wsl,
                    shell: None,
                    argv: vec!["wsl.exe".into(), "-d".into(), distro.clone()],
                });
            }
        }
    }
    out
}

/// Decode `wsl.exe -l -q` output (Windows commonly emits UTF-16LE with/without BOM, or UTF-8).
pub fn parse_wsl_list_output(raw: &[u8]) -> Vec<String> {
    let text = if raw.len() >= 2 && raw[0] == 0xFF && raw[1] == 0xFE {
        decode_utf16le(&raw[2..])
    } else if raw.len() >= 4 && raw.iter().skip(1).step_by(2).take(8).all(|&b| b == 0) {
        decode_utf16le(raw)
    } else {
        String::from_utf8_lossy(raw).into_owned()
    };

    let mut distros = Vec::new();
    let mut seen = HashSet::new();
    for line in text.lines() {
        let cleaned = line
            .trim_matches(|c: char| c.is_whitespace() || c == '\0' || c == '\u{feff}' || c == '*')
            .trim();
        if cleaned.is_empty() {
            continue;
        }
        let lower = cleaned.to_ascii_lowercase();
        // Skip Docker Desktop internal helper distros and error banners
        if lower.starts_with("docker-desktop")
            || lower.contains("windows subsystem for linux")
            || lower.contains("no installed distributions")
            || lower.contains("has no installed")
        {
            continue;
        }
        if seen.insert(lower) {
            distros.push(cleaned.to_string());
        }
    }
    distros
}

fn decode_utf16le(bytes: &[u8]) -> String {
    let u16s: Vec<u16> = bytes
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect();
    String::from_utf16_lossy(&u16s)
}

/// Probe shells installed on the local machine (Windows, macOS, or Linux).
pub async fn probe_local_shells() -> HostShellCatalog {
    #[cfg(target_os = "windows")]
    {
        let has_pwsh = find_on_path("pwsh.exe")
            || PathBuf::from(r"C:\Program Files\PowerShell\7\pwsh.exe").exists();
        let has_git_bash = PathBuf::from(r"C:\Program Files\Git\bin\bash.exe").exists();
        let has_wsl = find_on_path("wsl.exe")
            || PathBuf::from(r"C:\Windows\System32\wsl.exe").exists();
        let wsl_distros = if has_wsl {
            let mut cmd = Command::new("wsl.exe");
            cmd.args(["-l", "-q"])
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null());
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
            match timeout(Duration::from_secs(3), cmd.output()).await {
                Ok(Ok(out)) if out.status.success() => parse_wsl_list_output(&out.stdout),
                _ => Vec::new(),
            }
        } else {
            Vec::new()
        };
        HostShellCatalog {
            os: RemoteOs::Windows,
            profiles: default_windows_profiles(has_pwsh, has_wsl, has_git_bash, &wsl_distros),
            probed: true,
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        let os = if cfg!(target_os = "macos") {
            RemoteOs::MacOs
        } else {
            RemoteOs::Linux
        };
        let mut found: Vec<(String, String)> = Vec::new();
        for name in ["zsh", "bash", "fish", "nu", "sh"] {
            if let Some(path) = find_unix_shell(name) {
                found.push((name.to_string(), path));
            }
        }
        let profiles = build_unix_profiles(&found);
        HostShellCatalog {
            os,
            profiles,
            probed: true,
        }
    }
}

#[cfg(target_os = "windows")]
fn find_on_path(exe: &str) -> bool {
    if let Ok(path_env) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_env) {
            if dir.join(exe).exists() {
                return true;
            }
        }
    }
    false
}

#[cfg(not(target_os = "windows"))]
fn find_unix_shell(name: &str) -> Option<String> {
    let candidates = [
        format!("/opt/homebrew/bin/{name}"),
        format!("/usr/local/bin/{name}"),
        format!("/bin/{name}"),
        format!("/usr/bin/{name}"),
    ];
    for c in &candidates {
        if PathBuf::from(c).exists() {
            return Some(c.clone());
        }
    }
    if let Ok(path_env) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_env) {
            let p = dir.join(name);
            if p.exists() {
                return Some(p.to_string_lossy().into_owned());
            }
        }
    }
    None
}

fn build_unix_profiles(found: &[(String, String)]) -> Vec<ShellProfile> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for (name, path) in found {
        let lower = name.to_ascii_lowercase();
        if !seen.insert(lower.clone()) {
            continue;
        }
        let (label, kind, argv) = match lower.as_str() {
            "zsh" => ("Zsh", ShellKind::Zsh, vec![path.clone(), "-l".into()]),
            "bash" => ("Bash", ShellKind::Bash, vec![path.clone(), "-l".into()]),
            "fish" => ("Fish", ShellKind::Fish, vec![path.clone(), "-l".into()]),
            "nu" => ("Nushell", ShellKind::Nushell, vec![path.clone()]),
            "sh" => ("POSIX sh", ShellKind::Sh, vec![path.clone()]),
            _ => (name.as_str(), ShellKind::Other, vec![path.clone()]),
        };
        out.push(ShellProfile {
            id: lower,
            label: label.to_string(),
            kind,
            shell: Some(path.clone()),
            argv,
        });
    }
    out
}

const UNIX_PROBE_SCRIPT: &str = r#"printf 'OS=%s\n' "$(uname -s 2>/dev/null || echo unknown)"; for s in zsh bash fish nu sh; do p=$(command -v "$s" 2>/dev/null || true); if [ -n "$p" ]; then printf 'SHELL=%s:%s\n' "$s" "$p"; fi; done"#;

const WIN_PS_PROBE_SCRIPT: &str = r#"Write-Output "OS=Windows"; if (Get-Command pwsh.exe -ErrorAction SilentlyContinue) { Write-Output "WIN=pwsh" }; if (Test-Path "C:\Program Files\Git\bin\bash.exe") { Write-Output "WIN=git-bash" }; if (Get-Command wsl.exe -ErrorAction SilentlyContinue) { Write-Output "WIN=wsl"; try { $out = & wsl.exe -l -q 2>$null; foreach ($l in $out) { $c = ($l -replace '\0','').Trim(); if ($c) { Write-Output "WSL=$c" } } } catch {} }"#;

/// Parse structured probe output emitted by either `UNIX_PROBE_SCRIPT` or `WIN_PS_PROBE_SCRIPT`.
pub fn parse_remote_probe_output(text: &str) -> HostShellCatalog {
    let mut os = RemoteOs::Unknown;
    let mut unix_shells: Vec<(String, String)> = Vec::new();
    let mut has_pwsh = false;
    let mut has_git_bash = false;
    let mut has_wsl = false;
    let mut wsl_distros: Vec<String> = Vec::new();

    for raw_line in text.lines() {
        let line = raw_line.trim().trim_matches('\0');
        if let Some(val) = line.strip_prefix("OS=") {
            let low = val.trim().to_ascii_lowercase();
            if low.contains("darwin") || low.contains("mac") {
                os = RemoteOs::MacOs;
            } else if low.contains("linux") {
                os = RemoteOs::Linux;
            } else if low.contains("win") || low.contains("mingw") || low.contains("msys") {
                os = RemoteOs::Windows;
            }
        } else if let Some(rest) = line.strip_prefix("SHELL=") {
            if let Some((name, path)) = rest.split_once(':') {
                let n = name.trim();
                let p = path.trim();
                if !n.is_empty() && !p.is_empty() {
                    unix_shells.push((n.to_string(), p.to_string()));
                }
            }
        } else if let Some(feat) = line.strip_prefix("WIN=") {
            os = RemoteOs::Windows;
            match feat.trim() {
                "pwsh" => has_pwsh = true,
                "git-bash" => has_git_bash = true,
                "wsl" => has_wsl = true,
                _ => {}
            }
        } else if let Some(distro) = line.strip_prefix("WSL=") {
            os = RemoteOs::Windows;
            has_wsl = true;
            for d in parse_wsl_list_output(distro.as_bytes()) {
                if !wsl_distros.contains(&d) {
                    wsl_distros.push(d);
                }
            }
        }
    }

    let profiles = if os == RemoteOs::Windows {
        default_windows_profiles(has_pwsh, has_wsl, has_git_bash, &wsl_distros)
    } else {
        build_unix_profiles(&unix_shells)
    };
    HostShellCatalog {
        os,
        profiles,
        probed: !text.trim().is_empty(),
    }
}

/// Probe installed shells on a remote (or local) `herdr-core` daemon using `machine.exec`.
pub async fn probe_remote_shells_via_herdr(client: &HerdrClient) -> HostShellCatalog {
    // 1. Try Unix `sh -c` first
    if let Ok((code, out)) = client
        .exec_command(&["sh", "-c", UNIX_PROBE_SCRIPT], 4)
        .await
    {
        if code == 0 {
            let parsed = parse_remote_probe_output(&String::from_utf8_lossy(&out));
            if !parsed.profiles.is_empty() {
                return parsed;
            }
        }
    }
    // 2. Try Windows `powershell.exe` probe (detects pwsh, cmd, Git Bash, and live WSL distros)
    if let Ok((code, out)) = client
        .exec_command(
            &[
                "powershell.exe",
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                WIN_PS_PROBE_SCRIPT,
            ],
            5,
        )
        .await
    {
        if code == 0 {
            let parsed = parse_remote_probe_output(&String::from_utf8_lossy(&out));
            if !parsed.profiles.is_empty() {
                return parsed;
            }
        }
    }
    HostShellCatalog::default()
}

fn encode_powershell_utf16le_base64(script: &str) -> String {
    use base64::Engine as _;
    let mut bytes = Vec::with_capacity(script.len() * 2);
    for unit in script.encode_utf16() {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

/// Probe installed shells on a remote SSH Rex host (reusing SSH ControlMaster mux & auth).
pub async fn probe_remote_shells_via_ssh(ssh_target_raw: &str) -> HostShellCatalog {
    let (ssh_target, jump_host) = crate::config::split_ssh_authority_and_jump(ssh_target_raw);
    let ssh_url = if ssh_target.to_ascii_lowercase().starts_with("ssh://") {
        ssh_target.to_string()
    } else {
        format!("ssh://{ssh_target}")
    };
    let build_ssh = || {
        let mut cmd = Command::new("ssh");
        cmd.arg("-T")
            .arg("-o")
            .arg("ConnectTimeout=5")
            .arg("-o")
            .arg("ClearAllForwardings=yes");
        crate::ssh::configure_ssh_auth(&mut cmd, ssh_target_raw);
        if let Some(jump) = jump_host {
            if let Ok(Some(j)) = crate::config::normalize_jump_host(jump) {
                cmd.arg("-J").arg(j);
            }
        }
        #[cfg(unix)]
        if let Some(ctl) = crate::rex::transport::ssh_control_path(ssh_target_raw) {
            cmd.args([
                "-o",
                "ControlMaster=auto",
                "-o",
                &format!("ControlPath={}", ctl.display()),
                "-o",
                "ControlPersist=60",
            ]);
        }
        #[cfg(target_os = "windows")]
        {
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        cmd
    };

    // Try Unix probe first; if remote is Windows OpenSSH, fall back to PowerShell probe
    let mut cmd = build_ssh();
    cmd.arg("--").arg(&ssh_url).arg(UNIX_PROBE_SCRIPT);
    if let Ok(out) = crate::ssh::run_ssh_command_output(
        cmd,
        Duration::from_secs(6),
        "Remote shell probe timed out",
    )
    .await
    {
        if out.status.success() {
            let parsed = parse_remote_probe_output(&String::from_utf8_lossy(&out.stdout));
            if !parsed.profiles.is_empty() {
                return parsed;
            }
        }
    }

    // Fallback for Windows OpenSSH targets (-EncodedCommand avoids cmd.exe / PowerShell quoting issues)
    let encoded_ps = encode_powershell_utf16le_base64(WIN_PS_PROBE_SCRIPT);
    let mut wcmd = build_ssh();
    wcmd.arg("--").arg(&ssh_url).arg(format!(
        "powershell.exe -NoProfile -NonInteractive -EncodedCommand {encoded_ps}"
    ));
    if let Ok(out) = crate::ssh::run_ssh_command_output(
        wcmd,
        Duration::from_secs(6),
        "Remote shell probe timed out",
    )
    .await
    {
        if out.status.success() {
            let parsed = parse_remote_probe_output(&String::from_utf8_lossy(&out.stdout));
            if !parsed.profiles.is_empty() {
                return parsed;
            }
        }
    }

    HostShellCatalog::default()
}

/// Probe remote OS and available shells over an HTTP(S) Rex control connection using
/// `server.status` (detects `npipe://` -> Windows vs Unix) and optional `terminal.list_dir`
/// probes on a sample block.
pub async fn probe_remote_shells_via_rex_http(
    client: &ControlClient,
    sample_block: Option<(String, String)>,
) -> HostShellCatalog {
    let mut os = RemoteOs::Unknown;
    if let Ok(status) = client.call("server.status", None).await {
        let is_win = status
            .get("listeners")
            .and_then(|v| v.as_array())
            .is_some_and(|arr| {
                arr.iter().any(|item| {
                    item.get("transport").and_then(|t| t.as_str()) == Some("named_pipe")
                        || item
                            .get("endpoint")
                            .and_then(|e| e.as_str())
                            .is_some_and(|e| e.starts_with("npipe://"))
                })
            });
        if is_win {
            os = RemoteOs::Windows;
        }
    }

    let list_dir = |sid: &str, bid: &str, path: &str| {
        let c = client.clone();
        let sid = sid.to_string();
        let bid = bid.to_string();
        let path = path.to_string();
        async move {
            let res = c
                .call(
                    "com.superlogical.terminal.list_dir",
                    Some(json!({
                        "session_id": sid,
                        "block_id": bid,
                        "args": { "path": path, "include_files": true }
                    })),
                )
                .await
                .ok()?;
            let mut names = HashSet::new();
            for key in ["entries", "files", "directories", "items"] {
                if let Some(arr) = res.get(key).and_then(|v| v.as_array()) {
                    for item in arr {
                        if let Some(s) = item.as_str() {
                            names.insert(s.to_ascii_lowercase());
                        } else if let Some(s) = item.get("name").and_then(|n| n.as_str()) {
                            names.insert(s.to_ascii_lowercase());
                        }
                    }
                }
            }
            Some(names)
        }
    };

    if os == RemoteOs::Windows {
        let mut has_pwsh = true;
        let mut has_git_bash = false;
        let mut has_wsl = true;
        if let Some((sid, bid)) = sample_block {
            if let Some(ps7) = list_dir(&sid, &bid, r"C:\Program Files\PowerShell\7").await {
                has_pwsh = ps7.contains("pwsh.exe");
            }
            if let Some(gitbin) = list_dir(&sid, &bid, r"C:\Program Files\Git\bin").await {
                has_git_bash = gitbin.contains("bash.exe");
            }
            if let Some(sys32) = list_dir(&sid, &bid, r"C:\Windows\System32").await {
                if !sys32.is_empty() {
                    has_wsl = sys32.contains("wsl.exe");
                }
            }
        }
        return HostShellCatalog {
            os: RemoteOs::Windows,
            profiles: default_windows_profiles(has_pwsh, has_wsl, has_git_bash, &[]),
            probed: true,
        };
    }

    // Unix HTTP Rex host: probe `/opt/homebrew/bin`, `/usr/bin`, `/bin` if we have a sample block
    if let Some((sid, bid)) = sample_block {
        let mut found: Vec<(String, String)> = Vec::new();
        for dir in ["/opt/homebrew/bin", "/usr/local/bin", "/bin", "/usr/bin"] {
            if let Some(entries) = list_dir(&sid, &bid, dir).await {
                if dir == "/opt/homebrew/bin" && !entries.is_empty() {
                    os = RemoteOs::MacOs;
                }
                for sh in ["zsh", "bash", "fish", "nu", "sh"] {
                    if entries.contains(sh) && !found.iter().any(|(n, _)| n == sh) {
                        found.push((sh.to_string(), format!("{dir}/{sh}")));
                    }
                }
            }
        }
        if !found.is_empty() {
            if os == RemoteOs::Unknown {
                os = RemoteOs::Linux;
            }
            return HostShellCatalog {
                os,
                profiles: build_unix_profiles(&found),
                probed: true,
            };
        }
    }

    HostShellCatalog::fallback_for_os(if os == RemoteOs::Unknown {
        RemoteOs::Linux
    } else {
        os
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_utf16le_and_utf8_wsl_distro_lists() {
        // UTF-16LE with BOM + docker-desktop entries filtered out
        let text = "Ubuntu-24.04\r\ndocker-desktop\r\ndocker-desktop-data\r\nDebian\r\n";
        let mut bytes = vec![0xFFu8, 0xFEu8];
        for u in text.encode_utf16() {
            bytes.extend_from_slice(&u.to_le_bytes());
        }
        assert_eq!(
            parse_wsl_list_output(&bytes),
            vec!["Ubuntu-24.04".to_string(), "Debian".to_string()]
        );

        let utf8 = b"* Ubuntu\nArch\n";
        assert_eq!(
            parse_wsl_list_output(utf8),
            vec!["Ubuntu".to_string(), "Arch".to_string()]
        );
    }

    #[test]
    fn parses_unix_and_windows_remote_probe_output_and_builds_rex_options() {
        let win_out = "OS=Windows\nWIN=pwsh\nWIN=git-bash\nWIN=wsl\nWSL=Ubuntu-22.04\nWSL=Debian\n";
        let win_cat = parse_remote_probe_output(win_out);
        assert_eq!(win_cat.os, RemoteOs::Windows);
        let ids: Vec<&str> = win_cat.profiles.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(
            ids,
            vec!["pwsh", "powershell", "cmd", "git-bash", "wsl", "wsl:Ubuntu-22.04", "wsl:Debian"]
        );

        // Verify Rex options for cmd.exe and WSL distro use `shell: "none"` + `command: [...]`
        let cmd_prof = win_cat.find("cmd").unwrap();
        let mut opts = serde_json::Map::new();
        cmd_prof.apply_to_rex_options(&mut opts);
        assert_eq!(opts.get("shell"), Some(&json!("none")));
        assert_eq!(opts.get("command"), Some(&json!(["cmd.exe"])));

        let wsl_prof = win_cat.find("wsl:Ubuntu-22.04").unwrap();
        let mut wopts = serde_json::Map::new();
        wsl_prof.apply_to_rex_options(&mut wopts);
        assert_eq!(wopts.get("shell"), Some(&json!("none")));
        assert_eq!(wopts.get("command"), Some(&json!(["wsl.exe", "-d", "Ubuntu-22.04"])));
        assert_eq!(wsl_prof.herdr_argv(), vec!["wsl.exe", "-d", "Ubuntu-22.04"]);

        let unix_out = "OS=Darwin\nSHELL=zsh:/bin/zsh\nSHELL=bash:/bin/bash\nSHELL=fish:/opt/homebrew/bin/fish\n";
        let unix_cat = parse_remote_probe_output(unix_out);
        assert_eq!(unix_cat.os, RemoteOs::MacOs);
        let fish = unix_cat.find("fish").unwrap();
        let mut fopts = serde_json::Map::new();
        fish.apply_to_rex_options(&mut fopts);
        assert_eq!(fopts.get("shell"), Some(&json!("none")));
        assert_eq!(fopts.get("command"), Some(&json!(["/opt/homebrew/bin/fish", "-l"])));
    }
}
