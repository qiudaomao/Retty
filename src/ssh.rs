use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use tokio::process::Command;

/// Internal env var used when Retty invokes itself as OpenSSH's `SSH_ASKPASS` helper.
pub const ASKPASS_SECRET_ENV: &str = "RETTY_SSH_ASKPASS_SECRET";

fn password_store() -> &'static Mutex<HashMap<String, String>> {
    static STORE: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();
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

/// Register or clear the SSH password for a configured `ssh://` transport URL in memory.
/// Passwords are never embedded in URLs, logs, or error messages.
pub fn set_host_password(transport_url: &str, password: Option<&str>) {
    let Some(key) = canonical_ssh_key(transport_url) else {
        return;
    };
    if let Ok(mut map) = password_store().lock() {
        match password.filter(|p| !p.is_empty()) {
            Some(pw) => {
                map.insert(key, pw.to_string());
            }
            None => {
                map.remove(&key);
            }
        }
    }
}

/// Look up an in-memory SSH password for a raw `ssh_authority` (with optional `?jump=...`).
pub fn lookup_host_password(ssh_authority_raw: &str) -> Option<String> {
    let key = canonical_ssh_key(ssh_authority_raw)?;
    let map = password_store().lock().ok()?;
    if let Some(pw) = map.get(&key) {
        return Some(pw.clone());
    }
    // Also fall back to authority without `?jump=...` if stored under base authority
    let (auth, _) = crate::config::split_ssh_authority_and_jump(&key);
    map.get(auth).cloned()
}

/// Apply authentication arguments & environment to an OpenSSH `Command`.
/// - When no password is configured: sets `-o BatchMode=yes` (key / `ssh-agent` / `~/.ssh/config`).
/// - When a password is configured: configures OpenSSH `SSH_ASKPASS` pointing back to Retty itself
///   with `SSH_ASKPASS_REQUIRE=force`, `-o BatchMode=no`, `-o NumberOfPasswordPrompts=1`, and
///   `-o StrictHostKeyChecking=accept-new` (works on macOS, Linux, and Windows OpenSSH 8.4+).
pub fn configure_ssh_auth(cmd: &mut Command, ssh_authority_raw: &str) -> bool {
    configure_ssh_auth_with_password(cmd, lookup_host_password(ssh_authority_raw).as_deref())
}

pub fn configure_ssh_auth_with_password(cmd: &mut Command, password: Option<&str>) -> bool {
    let Some(pw) = password.filter(|p| !p.is_empty()) else {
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
        cmd.env("SSH_ASKPASS", exe);
        cmd.env("SSH_ASKPASS_REQUIRE", "force");
        cmd.env("DISPLAY", "retty:0");
        cmd.env(ASKPASS_SECRET_ENV, pw);
    }
    true
}

/// Remove any cached Unix OpenSSH `ControlMaster` sockets for an authority so updated credentials
/// (e.g. a newly edited SSH password) take effect immediately on reconnect.
#[cfg(unix)]
pub fn clear_ssh_control_sockets(ssh_authority_raw: &str) {
    let Some(key) = canonical_ssh_key(ssh_authority_raw) else {
        return;
    };
    let dir = dirs::cache_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("retty-ssh");
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    key.hash(&mut hasher);
    let h = hasher.finish();
    for prefix in ["c-", "hc-"] {
        let p = dir.join(format!("{prefix}{h:016x}"));
        let _ = std::fs::remove_file(p);
    }
}

#[cfg(not(unix))]
pub fn clear_ssh_control_sockets(_ssh_authority_raw: &str) {}

/// Format the response printed by Retty's built-in `SSH_ASKPASS` helper for a given OpenSSH prompt.
pub fn askpass_response_for_prompt(prompt: &str, secret: &str) -> String {
    let lower = prompt.to_ascii_lowercase();
    if lower.contains("continue connecting") || lower.contains("(yes/no") {
        "yes".to_string()
    } else {
        secret.to_string()
    }
}

/// If invoked by OpenSSH as `$SSH_ASKPASS` (signaled by `RETTY_SSH_ASKPASS_SECRET`),
/// print the credential response to stdout and return `true` so `main()` exits immediately
/// before initializing GPUI or creating any desktop window.
pub fn maybe_run_askpass_helper() -> bool {
    let Ok(secret) = std::env::var(ASKPASS_SECRET_ENV) else {
        return false;
    };
    let prompt = std::env::args().nth(1).unwrap_or_default();
    let reply = askpass_response_for_prompt(&prompt, &secret);
    println!("{reply}");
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
            .filter_map(|(k, v)| Some((k.to_string_lossy().into_owned(), v?.to_string_lossy().into_owned())))
            .collect();
        assert_eq!(envs.get("SSH_ASKPASS_REQUIRE").map(String::as_str), Some("force"));
        assert_eq!(envs.get(ASKPASS_SECRET_ENV).map(String::as_str), Some("my-pass"));
        assert!(envs.contains_key("SSH_ASKPASS"));
    }
}
