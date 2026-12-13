use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LocalDaemonProbe {
    pub rex_bin: Option<PathBuf>,
    pub herdr_core_bin: Option<PathBuf>,
}

/// Official OS-specific installation command for Rex Server.
pub fn rex_install_command() -> &'static str {
    if cfg!(target_os = "windows") {
        "winget source add --name rex --arg https://pkgs.superlogical.com/rex/winget --type Microsoft.Rest --explicit; winget install Superlogical.RexServer --source rex --installer-type msi; rex server install"
    } else {
        "curl -fsSL https://pkgs.superlogical.com/rex/install.sh | sh && rex server start"
    }
}

/// Official OS-specific installation command for `herdr-core` (None on native Windows where it runs via WSL / remote Linux).
pub fn herdr_core_install_command() -> Option<&'static str> {
    if cfg!(target_os = "windows") {
        None
    } else {
        Some("curl -fsSL https://releases.herdr.dev/core/install.sh | sh && herdr-core server start")
    }
}

/// Detect whether `rex` and/or `herdr-core` binaries are installed locally on this machine.
pub fn probe_local_daemons() -> LocalDaemonProbe {
    LocalDaemonProbe {
        rex_bin: find_rex_binary(),
        herdr_core_bin: find_herdr_core_binary(),
    }
}

fn find_in_path(names: &[&str]) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        for name in names {
            let cand = dir.join(name);
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    None
}

fn find_first_existing(candidates: Vec<PathBuf>) -> Option<PathBuf> {
    candidates.into_iter().find(|p| p.is_file())
}

fn find_rex_binary() -> Option<PathBuf> {
    let path_names: &[&str] = if cfg!(target_os = "windows") {
        &["rex.exe", "rex"]
    } else {
        &["rex"]
    };
    if let Some(found) = find_in_path(path_names) {
        return Some(found);
    }

    let mut cands = Vec::new();
    if let Some(home) = dirs::home_dir() {
        #[cfg(target_os = "macos")]
        {
            cands.push(home.join(
                "Library/Application Support/com.superlogical.rex/RexServer/Versions/Current/Rex Server.app/Contents/MacOS/rex",
            ));
            cands.push(PathBuf::from("/Applications/Rex.app/Contents/MacOS/rex"));
            cands.push(PathBuf::from("/opt/homebrew/bin/rex"));
        }
        #[cfg(not(target_os = "windows"))]
        {
            cands.push(home.join(".local/bin/rex"));
            cands.push(PathBuf::from("/usr/local/bin/rex"));
            cands.push(PathBuf::from("/usr/bin/rex"));
        }
        #[cfg(target_os = "windows")]
        {
            cands.push(home.join(r"AppData\Local\Programs\Rex\rex.exe"));
            cands.push(PathBuf::from(r"C:\Program Files\Superlogical\Rex Server\rex.exe"));
            cands.push(PathBuf::from(r"C:\Program Files\Rex\rex.exe"));
        }
    }
    find_first_existing(cands)
}

fn find_herdr_core_binary() -> Option<PathBuf> {
    let path_names: &[&str] = if cfg!(target_os = "windows") {
        &["herdr-core.exe", "hc.exe"]
    } else {
        &["herdr-core", "hc"]
    };
    if let Some(found) = find_in_path(path_names) {
        return Some(found);
    }

    let mut cands = Vec::new();
    if let Some(home) = dirs::home_dir() {
        #[cfg(target_os = "macos")]
        {
            cands.push(PathBuf::from(
                "/Applications/Sheprd.app/Contents/MacOS/herdr-core",
            ));
            cands.push(PathBuf::from("/opt/homebrew/bin/herdr-core"));
        }
        #[cfg(not(target_os = "windows"))]
        {
            cands.push(home.join(".local/bin/herdr-core"));
            cands.push(home.join(".local/bin/hc"));
            cands.push(PathBuf::from("/usr/local/bin/herdr-core"));
        }
        #[cfg(target_os = "windows")]
        {
            cands.push(home.join(r".local\bin\herdr-core.exe"));
        }
    }
    find_first_existing(cands)
}

/// Start an already-installed local Rex Server (`<rex> server start`).
pub fn start_local_rex(bin: &Path) -> Result<String, String> {
    let mut cmd = Command::new(bin);
    cmd.args(["server", "start"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let out = cmd
        .output()
        .map_err(|e| format!("failed to run {}: {e}", bin.display()))?;
    if out.status.success() {
        Ok("Rex Server started".to_string())
    } else {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
        let msg = if !stderr.is_empty() { stderr } else { stdout };
        Err(if msg.is_empty() {
            format!("rex server start exited with {}", out.status)
        } else {
            msg
        })
    }
}

/// Start an already-installed local `herdr-core` server (`<herdr-core> server start`).
pub fn start_local_herdr_core(bin: &Path) -> Result<String, String> {
    let mut cmd = Command::new(bin);
    cmd.args(["server", "start"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let out = cmd
        .output()
        .map_err(|e| format!("failed to run {}: {e}", bin.display()))?;
    if out.status.success() {
        Ok("herdr-core started".to_string())
    } else {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
        let msg = if !stderr.is_empty() { stderr } else { stdout };
        Err(if msg.is_empty() {
            format!("herdr-core server start exited with {}", out.status)
        } else {
            msg
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn install_commands_are_non_empty_and_platform_valid() {
        let rex_cmd = rex_install_command();
        assert!(!rex_cmd.is_empty());
        assert!(rex_cmd.contains("superlogical.com/rex"));
        #[cfg(not(target_os = "windows"))]
        {
            let hc_cmd = herdr_core_install_command().expect("herdr-core command on unix");
            assert!(hc_cmd.contains("releases.herdr.dev/core"));
        }
    }
}
