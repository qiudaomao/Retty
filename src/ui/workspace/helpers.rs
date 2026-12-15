use super::*;

/// Return true if a terminal pane without an explicit OSC 7501 `program_status` is actively
/// running a non-shell foreground command (e.g. `cargo`, `ssh`, `python`, `vim`, `make`).
/// Idle interactive shells (`zsh`, `bash`, `fish`, `pwsh.exe`, `powershell.exe`, `cmd.exe`, etc.)
/// and exited panes return false.
pub(super) fn is_running_shell_command(meta: Option<&BlockMeta>, program: &str) -> bool {
    let Some(m) = meta else {
        return false;
    };
    if m.exited {
        return false;
    }
    let trimmed = program.trim();
    if trimmed.is_empty() {
        return false;
    }
    // Unwrap quoted paths and strip trailing args after Windows executable extensions.
    let raw = if let Some(q) = trimmed.chars().next().filter(|&c| c == '"' || c == '\'') {
        let rest = &trimmed[q.len_utf8()..];
        rest.split(q).next().unwrap_or(rest).trim()
    } else {
        let lc = trimmed.to_ascii_lowercase();
        let mut end = trimmed.len();
        for ext in [".exe", ".cmd", ".bat", ".com"] {
            if let Some(pos) = lc.find(ext) {
                let after = pos + ext.len();
                if after == trimmed.len() || trimmed[after..].starts_with(char::is_whitespace) {
                    end = after;
                    break;
                }
            }
        }
        &trimmed[..end]
    };
    let clean = raw
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("")
        .trim()
        .trim_matches(|c| c == '"' || c == '\'')
        .trim_start_matches('-')
        .to_ascii_lowercase();
    let clean = clean
        .strip_suffix(".exe")
        .or_else(|| clean.strip_suffix(".cmd"))
        .or_else(|| clean.strip_suffix(".bat"))
        .or_else(|| clean.strip_suffix(".com"))
        .unwrap_or(&clean);
    if clean.is_empty() {
        return false;
    }
    if clean.starts_with("pwsh-")
        || clean.starts_with("pwsh_")
        || clean.starts_with("powershell-")
        || clean.starts_with("powershell_")
        || clean.starts_with("zsh-")
        || clean.starts_with("bash-")
    {
        return false;
    }
    !matches!(
        clean,
        "zsh"
            | "bash"
            | "rbash"
            | "git-bash"
            | "sh"
            | "fish"
            | "dash"
            | "ash"
            | "ksh"
            | "csh"
            | "tcsh"
            | "nu"
            | "nushell"
            | "pwsh"
            | "powershell"
            | "windows powershell"
            | "cmd"
            | "command prompt"
            | "elvish"
            | "xonsh"
            | "conhost"
            | "openconsole"
            | "mintty"
            | "login"
            | "su"
            | "terminal"
    )
}

/// Match a sidebar session against a whitespace-tokenized search query across host label,
/// session name, tab titles, pane titles, running programs/agents, cwds, and detected Git repos/branches.
pub(super) fn session_matches_filter(host: &HostSnapshot, session: &SessionSummary, query: &str) -> bool {
    let tokens: Vec<String> = query
        .split_whitespace()
        .map(|tok| tok.to_ascii_lowercase())
        .filter(|tok| !tok.is_empty())
        .collect();
    if tokens.is_empty() {
        return true;
    }

    let mut hay = String::with_capacity(256);
    hay.push_str(&host.config.label);
    hay.push(' ');
    if session.label.trim().is_empty() {
        hay.push_str("default");
    } else {
        hay.push_str(&session.label);
    }
    if let Some(tag) = session.sync_tag.as_deref() {
        hay.push(' ');
        hay.push_str(tag);
    }
    if let Some(view) = host.views.get(&session.session_id) {
        for w in &view.windows {
            let rep_meta = representative_block(w, &host.blocks).and_then(|id| host.blocks.get(&id));
            hay.push(' ');
            hay.push_str(&window_title(w, rep_meta));
            for b in w.terminal_blocks() {
                if let Some(m) = host.blocks.get(&b.block_id) {
                    hay.push(' ');
                    hay.push_str(&block_title(Some(m)));
                    hay.push(' ');
                    hay.push_str(&program_name(Some(m)));
                    hay.push(' ');
                    hay.push_str(&display_program(Some(m)));
                    if let Some(ref pwd) = m.pwd {
                        hay.push(' ');
                        hay.push_str(pwd);
                    }
                }
            }
        }
    }
    for repo in host.session_git_repos(&session.session_id) {
        hay.push(' ');
        hay.push_str(&repo.repo_name);
        for wt in &repo.worktrees {
            hay.push(' ');
            hay.push_str(&wt.branch);
            hay.push(' ');
            hay.push_str(&wt.dir_name);
        }
    }
    let hay_lower = hay.to_ascii_lowercase();
    tokens.iter().all(|tok| hay_lower.contains(tok.as_str()))
}

/// Normalize modifier aliases for shortcut search tokens (e.g. `⌘` / `command` -> `cmd`).
pub(super) fn normalize_shortcut_query_token(tok: &str) -> String {
    match tok {
        "command" | "super" | "meta" | "win" | "⌘" => "cmd".into(),
        "control" | "⌃" => "ctrl".into(),
        "option" | "opt" | "⌥" => "alt".into(),
        "⇧" => "shift".into(),
        other => other.to_string(),
    }
}

/// Match an `AppAction` against a free-form search query:
/// - Always searches BOTH English (`Lang::En`) and the current language (`lang` / `Lang::Zh`)
///   so English terms like `"new tab"` work even when the UI is in Chinese.
/// - Matches shortcut queries with spaces or `+` (e.g. `"cmd t"`, `"alt t"`, `"ctrl shift d"`, `"cmd+1"`, `"⌘t"`).
pub(super) fn action_matches_query(action: AppAction, config: &AppConfig, lang: Lang, query: &str) -> bool {
    let q = query.trim().to_ascii_lowercase();
    if q.is_empty() {
        return true;
    }

    // 1. Bilingual text match (English + current language + Chinese + action id)
    let text_tokens: Vec<&str> = q.split_whitespace().filter(|t| !t.is_empty()).collect();
    let haystack = format!(
        "{} {} {} {} {} {} {}",
        action.title(),
        Lang::En.action_title(action),
        Lang::Zh.action_title(action),
        lang.action_title(action),
        action.category(),
        lang.action_category(action),
        action.id().replace('_', " "),
    )
    .to_ascii_lowercase();
    if !text_tokens.is_empty() && text_tokens.iter().all(|tok| haystack.contains(tok)) {
        return true;
    }

    // 2. Shortcut match (token-aware so "cmd t" matches "cmd+t" without falsely matching "cmd+shift+p")
    let raw_sc_tokens: Vec<String> = q
        .split(|c: char| c.is_whitespace() || c == '+')
        .filter(|t| !t.is_empty())
        .map(normalize_shortcut_query_token)
        .collect();
    let compact_q: String = q.chars().filter(|c| !c.is_whitespace() && *c != '+').collect();

    for sc in config.shortcuts_for(action) {
        let mut sc_tokens: Vec<&str> = Vec::with_capacity(5);
        if sc.platform {
            sc_tokens.push("cmd");
        }
        if sc.control {
            sc_tokens.push("ctrl");
        }
        if sc.alt {
            sc_tokens.push("alt");
        }
        if sc.shift {
            sc_tokens.push("shift");
        }
        sc_tokens.push(sc.key.as_str());

        if !raw_sc_tokens.is_empty()
            && raw_sc_tokens.iter().all(|qt| {
                sc_tokens.iter().any(|st| {
                    if qt.len() == 1 {
                        *st == qt.as_str()
                    } else {
                        *st == qt.as_str() || st.starts_with(qt.as_str())
                    }
                })
            })
        {
            return true;
        }

        let spec_compact: String = sc.to_spec().chars().filter(|c| *c != '+').collect();
        let caps_compact: String = sc
            .display_caps()
            .join("")
            .to_ascii_lowercase();
        if !compact_q.is_empty()
            && (spec_compact == compact_q || caps_compact == compact_q || caps_compact.contains(&compact_q))
        {
            return true;
        }
    }

    false
}
