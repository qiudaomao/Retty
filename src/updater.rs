use anyhow::{anyhow, Context, Result};
use serde::Deserialize;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReleaseUpdate {
    pub version: String,
    pub tag_name: String,
    pub release_name: String,
    pub notes: String,
    pub html_url: String,
    pub asset_name: String,
    pub asset_api_url: String,
    pub asset_browser_url: String,
    pub asset_size: u64,
    pub sha256sums_api_url: Option<String>,
    pub sha256sums_browser_url: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UpdateCheckOutcome {
    UpToDate { current: String, latest: String },
    Available(ReleaseUpdate),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UpdateInstallStage {
    Downloading,
    Verifying,
    Extracting,
    Installing,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UpdateStatus {
    Idle,
    Checking,
    UpToDate { latest: String },
    Available(ReleaseUpdate),
    Installing(UpdateInstallStage),
    Error(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReleaseHistoryEntry {
    pub version: String,
    pub tag_name: String,
    pub release_name: String,
    pub notes: String,
    pub published_at: String,
    pub html_url: String,
}

#[derive(Deserialize)]
struct GhRelease {
    tag_name: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    html_url: String,
    #[serde(default)]
    published_at: Option<String>,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    assets: Vec<GhAsset>,
}

#[derive(Deserialize)]
struct GhAsset {
    name: String,
    url: String,
    browser_download_url: String,
    #[serde(default)]
    size: u64,
}

/// Parsed semantic version (`major.minor.patch[-prerelease]`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SemVer {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub pre: Option<String>,
}

impl SemVer {
    pub fn parse(raw: &str) -> Option<Self> {
        let s = raw.trim().trim_start_matches(['v', 'V']);
        let s = s.split('+').next()?;
        let (core, pre) = match s.split_once('-') {
            Some((c, p)) => (c, Some(p.to_string())),
            None => (s, None),
        };
        let mut parts = core.split('.');
        let major = parts.next()?.parse::<u64>().ok()?;
        let minor = parts.next().unwrap_or("0").parse::<u64>().ok()?;
        let patch = parts.next().unwrap_or("0").parse::<u64>().ok()?;
        Some(Self {
            major,
            minor,
            patch,
            pre,
        })
    }
}

impl Ord for SemVer {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        (self.major, self.minor, self.patch)
            .cmp(&(other.major, other.minor, other.patch))
            .then_with(|| match (&self.pre, &other.pre) {
                (None, None) => std::cmp::Ordering::Equal,
                (None, Some(_)) => std::cmp::Ordering::Greater, // stable > pre-release
                (Some(_), None) => std::cmp::Ordering::Less,
                (Some(a), Some(b)) => a.cmp(b),
            })
    }
}

impl PartialOrd for SemVer {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

pub fn is_newer_version(current: &str, candidate: &str) -> bool {
    match (SemVer::parse(current), SemVer::parse(candidate)) {
        (Some(cur), Some(cand)) => cand > cur,
        _ => candidate.trim_start_matches(['v', 'V']) != current.trim_start_matches(['v', 'V']),
    }
}

/// Extract the matching language section (`en-US` first half, `zh-CN` second half) from
/// bilingual GitHub release notes.
///
/// Supported splitters:
/// 1. Explicit HTML comment marker `<!-- lang:zh-CN -->` (or `<!-- lang:zh -->` / `<!-- zh-CN -->`),
///    optionally followed by `<!-- lang:end -->` to strip shared footer metadata (like `Full Changelog`).
/// 2. Fallback Markdown horizontal rule (`---`, `***`, `___`) when the first half is English
///    and the second half contains Chinese text.
/// 3. Falls back to the original trimmed notes when no bilingual split is present.
pub fn select_localized_release_notes(raw: &str, is_zh: bool) -> String {
    let normalized = raw.replace("\r\n", "\n");
    let body = strip_after_end_marker(&normalized);

    // 1. Explicit language marker
    if let Some((en_raw, zh_raw)) = split_by_zh_marker(body) {
        let en = clean_release_section(en_raw);
        let zh = clean_release_section(zh_raw);
        if !en.is_empty() && !zh.is_empty() {
            return if is_zh { zh } else { en };
        }
    }

    // 2. Fallback: split by Markdown horizontal rule (`---`) when second half is Chinese
    if let Some((en_raw, zh_raw)) = split_by_hr_heuristic(body) {
        let en = clean_release_section(en_raw);
        let zh = clean_release_section(zh_raw);
        if !en.is_empty() && !zh.is_empty() {
            return if is_zh { zh } else { en };
        }
    }

    clean_release_section(body)
}

fn strip_after_end_marker(s: &str) -> &str {
    for (idx, line) in line_byte_offsets(s) {
        let t = line.trim().to_ascii_lowercase();
        if t == "<!-- lang:end -->" || t == "<!-- lang:common -->" {
            return &s[..idx];
        }
    }
    s
}

fn split_by_zh_marker(s: &str) -> Option<(&str, &str)> {
    for (idx, line) in line_byte_offsets(s) {
        let t = line.trim().to_ascii_lowercase();
        if t == "<!-- lang:zh-cn -->"
            || t == "<!-- lang:zh -->"
            || t == "<!-- zh-cn -->"
            || t == "<!-- lang:zh-hans -->"
        {
            let after = idx + line.len();
            return Some((&s[..idx], &s[after..]));
        }
    }
    None
}

fn is_hr_line(line: &str) -> bool {
    let t = line.trim();
    t.len() >= 3
        && (t.chars().all(|c| c == '-')
            || t.chars().all(|c| c == '*')
            || t.chars().all(|c| c == '_'))
}

fn count_cjk(s: &str) -> usize {
    s.chars()
        .filter(|&c| matches!(c as u32, 0x4E00..=0x9FFF | 0x3400..=0x4DBF))
        .count()
}

fn split_by_hr_heuristic(s: &str) -> Option<(&str, &str)> {
    for (idx, line) in line_byte_offsets(s) {
        if is_hr_line(line) {
            let before = &s[..idx];
            let after = &s[idx + line.len()..];
            if count_cjk(before) < 4 && count_cjk(after) >= 6 {
                return Some((before, after));
            }
        }
    }
    None
}

fn clean_release_section(s: &str) -> String {
    let mut lines: Vec<&str> = s.lines().collect();
    while let Some(&first) = lines.first() {
        let t = first.trim();
        let low = t.to_ascii_lowercase();
        if t.is_empty()
            || is_hr_line(t)
            || low == "<!-- lang:en-us -->"
            || low == "<!-- lang:en -->"
            || low == "<!-- en-us -->"
        {
            lines.remove(0);
        } else {
            break;
        }
    }
    while let Some(&last) = lines.last() {
        let t = last.trim();
        if t.is_empty() || is_hr_line(t) {
            lines.pop();
        } else {
            break;
        }
    }
    lines.join("\n")
}

fn line_byte_offsets(s: &str) -> Vec<(usize, &str)> {
    let mut out = Vec::new();
    let mut pos = 0;
    for part in s.split_inclusive('\n') {
        out.push((pos, part));
        pos += part.len();
    }
    out
}

/// Preferred release asset filenames for a given `(os, arch)`.
pub fn asset_candidates_for(os: &str, arch: &str) -> &'static [&'static str] {
    match (os, arch) {
        ("macos", "aarch64") => &[
            "Retty-macos-arm64.tar.gz",
            "Retty-macos-aarch64.tar.gz",
            "Retty-darwin-arm64.tar.gz",
        ],
        ("macos", "x86_64") => &[
            "Retty-macos-x86_64.tar.gz",
            "Retty-darwin-x86_64.tar.gz",
        ],
        ("windows", "x86_64") => &["Retty-windows-x86_64.zip", "Retty-win64.zip"],
        ("windows", "aarch64") => &["Retty-windows-arm64.zip", "Retty-windows-aarch64.zip"],
        ("linux", "x86_64") => &["Retty-linux-x86_64.tar.gz", "Retty-linux-amd64.tar.gz"],
        ("linux", "aarch64") => &["Retty-linux-arm64.tar.gz", "Retty-linux-aarch64.tar.gz"],
        _ => &[],
    }
}

/// Resolve an optional GitHub token from (1) config, (2) environment variables, or (3) `gh auth token`.
/// Returns `None` for anonymous public-repo access.
pub fn resolve_github_token(config_token: Option<&str>) -> Option<String> {
    if let Some(t) = config_token.map(str::trim).filter(|s| !s.is_empty()) {
        return Some(t.to_string());
    }
    for var in ["RETTY_GITHUB_TOKEN", "GITHUB_TOKEN", "GH_TOKEN"] {
        if let Ok(val) = std::env::var(var) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    let mut cmd = Command::new("gh");
    cmd.args(["auth", "token"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    configure_no_window(&mut cmd);
    if let Ok(out) = cmd.output() {
        if out.status.success() {
            let tok = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !tok.is_empty() {
                return Some(tok);
            }
        }
    }
    None
}

fn configure_no_window(_cmd: &mut Command) {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        _cmd.creation_flags(CREATE_NO_WINDOW);
    }
}

fn curl_bin() -> &'static str {
    if cfg!(target_os = "windows") {
        "curl.exe"
    } else {
        "curl"
    }
}

/// Normalize an optional user-supplied proxy address for curl (`--proxy`).
/// Bare `host:port` values default to `http://host:port`; empty strings return `None`.
pub fn normalize_proxy_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.contains("://") {
        Some(trimmed.to_string())
    } else {
        Some(format!("http://{trimmed}"))
    }
}

fn apply_curl_network_flags(cmd: &mut Command, ignore_tls_errors: bool, proxy: Option<&str>) {
    if let Some(proxy_url) = proxy.and_then(normalize_proxy_url) {
        cmd.args(["--proxy", &proxy_url]);
    }
    if ignore_tls_errors {
        cmd.arg("--insecure");
        if proxy.and_then(normalize_proxy_url).is_some() {
            cmd.arg("--proxy-insecure");
        }
        #[cfg(target_os = "windows")]
        {
            // Corporate MITM proxies on Windows often also fail Schannel CRL/OCSP revocation checks.
            cmd.arg("--ssl-no-revoke");
        }
    }
}

fn curl_get_text(
    url: &str,
    accept: &str,
    token: Option<&str>,
    ignore_tls_errors: bool,
    proxy: Option<&str>,
) -> Result<(u16, String)> {
    let mut cmd = Command::new(curl_bin());
    cmd.args([
        "-sSL",
        "--connect-timeout",
        "10",
        "--max-time",
        "30",
        "-H",
        &format!("User-Agent: Retty/{CURRENT_VERSION}"),
        "-H",
        &format!("Accept: {accept}"),
        "-H",
        "X-GitHub-Api-Version: 2022-11-28",
    ]);
    apply_curl_network_flags(&mut cmd, ignore_tls_errors, proxy);
    if let Some(tok) = token {
        cmd.args(["-H", &format!("Authorization: Bearer {tok}")]);
    }
    cmd.args(["-w", "\n%{http_code}", url])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    configure_no_window(&mut cmd);
    let out = cmd
        .output()
        .with_context(|| format!("failed to invoke {} for GitHub update check", curl_bin()))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(anyhow!(if stderr.is_empty() {
            format!("curl failed with status {}", out.status)
        } else {
            stderr
        }));
    }
    let full = String::from_utf8_lossy(&out.stdout);
    let (body, code_str) = full
        .rsplit_once('\n')
        .unwrap_or(("", full.trim()));
    let status: u16 = code_str.trim().parse().unwrap_or(0);
    Ok((status, body.to_string()))
}

fn curl_download_file(
    url: &str,
    accept: &str,
    token: Option<&str>,
    dest: &Path,
    ignore_tls_errors: bool,
    proxy: Option<&str>,
) -> Result<()> {
    let mut cmd = Command::new(curl_bin());
    cmd.args([
        "-fsSL",
        "--connect-timeout",
        "15",
        "--max-time",
        "300",
        "-H",
        &format!("User-Agent: Retty/{CURRENT_VERSION}"),
        "-H",
        &format!("Accept: {accept}"),
    ]);
    apply_curl_network_flags(&mut cmd, ignore_tls_errors, proxy);
    if let Some(tok) = token {
        cmd.args(["-H", &format!("Authorization: Bearer {tok}")]);
    }
    cmd.args(["-o"])
        .arg(dest)
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    configure_no_window(&mut cmd);
    let out = cmd
        .output()
        .with_context(|| format!("failed to run {} download", curl_bin()))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(anyhow!(if stderr.is_empty() {
            format!("download failed ({})", out.status)
        } else {
            stderr
        }));
    }
    Ok(())
}

/// Parse GitHub's `/releases/latest` JSON payload and select the release asset matching `(os, arch)`.
pub fn parse_release_json(
    json_body: &str,
    current_version: &str,
    os: &str,
    arch: &str,
) -> Result<UpdateCheckOutcome> {
    let rel: GhRelease = serde_json::from_str(json_body).context("invalid GitHub release JSON")?;
    let latest_clean = rel.tag_name.trim().trim_start_matches(['v', 'V']).to_string();
    if !is_newer_version(current_version, &rel.tag_name) {
        return Ok(UpdateCheckOutcome::UpToDate {
            current: current_version.to_string(),
            latest: latest_clean,
        });
    }

    let candidates = asset_candidates_for(os, arch);
    let matched = candidates
        .iter()
        .find_map(|&want| rel.assets.iter().find(|a| a.name.eq_ignore_ascii_case(want)))
        .or_else(|| {
            // Loose fallback: match OS keyword + archive extension
            let os_kw = match os {
                "macos" => "macos",
                "windows" => "windows",
                "linux" => "linux",
                _ => os,
            };
            let ext = if os == "windows" { ".zip" } else { ".tar.gz" };
            rel.assets.iter().find(|a| {
                let lower = a.name.to_ascii_lowercase();
                lower.contains(os_kw) && lower.ends_with(ext)
            })
        })
        .ok_or_else(|| {
            anyhow!(
                "Release {} does not include a package for {os}-{arch}",
                rel.tag_name
            )
        })?;

    let sha_asset = rel.assets.iter().find(|a| {
        let n = a.name.to_ascii_lowercase();
        n == "sha256sums.txt" || n == "checksums.txt"
    });

    Ok(UpdateCheckOutcome::Available(ReleaseUpdate {
        version: latest_clean,
        tag_name: rel.tag_name.clone(),
        release_name: rel
            .name
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| rel.tag_name.clone()),
        notes: rel.body.unwrap_or_default().trim().to_string(),
        html_url: rel.html_url,
        asset_name: matched.name.clone(),
        asset_api_url: matched.url.clone(),
        asset_browser_url: matched.browser_download_url.clone(),
        asset_size: matched.size,
        sha256sums_api_url: sha_asset.map(|a| a.url.clone()),
        sha256sums_browser_url: sha_asset.map(|a| a.browser_download_url.clone()),
    }))
}

/// Query GitHub Releases for the latest version of `repo` (e.g. `"qiudaomao/Retty"`).
pub fn check_latest_release(
    repo: &str,
    config_token: Option<&str>,
    ignore_tls_errors: bool,
    proxy: Option<&str>,
) -> Result<UpdateCheckOutcome> {
    let repo = repo.trim().trim_matches('/');
    if !repo.contains('/') {
        return Err(anyhow!("Invalid GitHub repository: {repo} (expected owner/repo)"));
    }
    let token = resolve_github_token(config_token);
    let url = format!("https://api.github.com/repos/{repo}/releases/latest");
    let (status, body) = curl_get_text(
        &url,
        "application/vnd.github+json",
        token.as_deref(),
        ignore_tls_errors,
        proxy,
    )?;
    match status {
        200 => parse_release_json(
            &body,
            CURRENT_VERSION,
            std::env::consts::OS,
            std::env::consts::ARCH,
        ),
        404 => {
            if token.is_none() {
                Err(anyhow!(
                    "No published release found (if {repo} is private, run `gh auth login` or set GITHUB_TOKEN)"
                ))
            } else {
                Err(anyhow!("No published GitHub release found yet for {repo}"))
            }
        }
        401 | 403 => Err(anyhow!(
            "GitHub API rejected credentials ({status}); check your token or rate limit"
        )),
        other => Err(anyhow!("GitHub API returned HTTP {other}")),
    }
}

pub fn parse_recent_releases_json(json_body: &str) -> Result<Vec<ReleaseHistoryEntry>> {
    let releases: Vec<GhRelease> =
        serde_json::from_str(json_body).context("failed to parse GitHub releases list JSON")?;
    let mut out = Vec::new();
    for rel in releases {
        if rel.draft || rel.tag_name.trim().is_empty() {
            continue;
        }
        let version = rel
            .tag_name
            .trim()
            .trim_start_matches(['v', 'V'])
            .to_string();
        let published_at = rel
            .published_at
            .as_deref()
            .and_then(|s| s.split('T').next())
            .unwrap_or("")
            .to_string();
        let release_name = rel
            .name
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| rel.tag_name.clone());
        out.push(ReleaseHistoryEntry {
            version,
            tag_name: rel.tag_name,
            release_name,
            notes: rel.body.unwrap_or_default().trim().to_string(),
            published_at,
            html_url: rel.html_url,
        });
    }
    Ok(out)
}

/// Fetch recent published GitHub releases for `repo` (e.g. `"qiudaomao/Retty"`).
pub fn fetch_recent_releases(
    repo: &str,
    config_token: Option<&str>,
    ignore_tls_errors: bool,
    proxy: Option<&str>,
    limit: usize,
) -> Result<Vec<ReleaseHistoryEntry>> {
    let repo = repo.trim().trim_matches('/');
    if !repo.contains('/') {
        return Err(anyhow!("Invalid GitHub repository: {repo} (expected owner/repo)"));
    }
    let per_page = limit.clamp(1, 30);
    let token = resolve_github_token(config_token);
    let url = format!("https://api.github.com/repos/{repo}/releases?per_page={per_page}");
    let (status, body) = curl_get_text(
        &url,
        "application/vnd.github+json",
        token.as_deref(),
        ignore_tls_errors,
        proxy,
    )?;
    match status {
        200 => parse_recent_releases_json(&body),
        404 => Err(anyhow!("No published GitHub releases found for {repo}")),
        401 | 403 => Err(anyhow!(
            "GitHub API rejected credentials ({status}); check your token or rate limit"
        )),
        other => Err(anyhow!("GitHub API returned HTTP {other}")),
    }
}

/// Returns true when running inside a Linux Flatpak sandbox (where `/app` is read-only).
pub fn is_flatpak() -> bool {
    cfg!(target_os = "linux")
        && (std::env::var_os("FLATPAK_ID").is_some() || Path::new("/.flatpak-info").exists())
}

/// Download, optionally SHA-256 verify, extract, and install a release update, then spawn a
/// detached relaunch helper. Callers should quit the current app immediately after `Ok(())`.
pub fn download_and_install(
    update: &ReleaseUpdate,
    config_token: Option<&str>,
    ignore_tls_errors: bool,
    proxy: Option<&str>,
    on_progress: impl Fn(UpdateInstallStage),
) -> Result<()> {
    if is_flatpak() {
        return Err(anyhow!(
            "Self-update is disabled inside Flatpak. Download Retty-linux-x86_64.flatpak from Releases and run: flatpak install --user --reinstall Retty-linux-x86_64.flatpak"
        ));
    }
    let token = resolve_github_token(config_token);
    let update_root = dirs::cache_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("retty-update");
    let work_dir = update_root.join(format!(
        "{}-{}",
        update.tag_name.replace(['/', '\\', ' '], "_"),
        std::process::id()
    ));
    let staging_dir = work_dir.join("staging");
    let _ = fs::remove_dir_all(&work_dir);
    fs::create_dir_all(&staging_dir).context("create OTA staging directory")?;

    let archive_path = work_dir.join(&update.asset_name);

    // 1. Download archive (use GitHub API asset URL + octet-stream when token is present so private repos work!)
    on_progress(UpdateInstallStage::Downloading);
    let (dl_url, dl_accept) = if token.is_some() {
        (update.asset_api_url.as_str(), "application/octet-stream")
    } else {
        (update.asset_browser_url.as_str(), "*/*")
    };
    curl_download_file(
        dl_url,
        dl_accept,
        token.as_deref(),
        &archive_path,
        ignore_tls_errors,
        proxy,
    )
        .with_context(|| format!("downloading {}", update.asset_name))?;

    // 2. Verify SHA-256 if SHA256SUMS.txt is published with the release
    if let (Some(api_url), Some(browser_url)) = (
        update.sha256sums_api_url.as_deref(),
        update.sha256sums_browser_url.as_deref(),
    ) {
        on_progress(UpdateInstallStage::Verifying);
        let (sum_url, sum_accept) = if token.is_some() {
            (api_url, "application/octet-stream")
        } else {
            (browser_url, "text/plain")
        };
        let (code, sums_text) = curl_get_text(
            sum_url,
            sum_accept,
            token.as_deref(),
            ignore_tls_errors,
            proxy,
        )?;
        if code == 200 {
            if let Some(expected_hex) = parse_sha256sums(&sums_text, &update.asset_name) {
                let bytes = fs::read(&archive_path).context("read downloaded archive for checksum")?;
                let actual_hex = sha256_hex(&bytes);
                if !actual_hex.eq_ignore_ascii_case(&expected_hex) {
                    let _ = fs::remove_dir_all(&work_dir);
                    return Err(anyhow!(
                        "SHA-256 checksum mismatch for {} (expected {}, got {})",
                        update.asset_name,
                        expected_hex,
                        actual_hex
                    ));
                }
            }
        }
    }

    // 3. Extract archive
    on_progress(UpdateInstallStage::Extracting);
    extract_archive(&archive_path, &staging_dir)?;

    // 4. Platform-specific atomic replace + detached relaunch
    on_progress(UpdateInstallStage::Installing);
    let current_exe = std::env::current_exe().context("resolve current executable path")?;
    apply_staged_update(&staging_dir, &work_dir, &current_exe)?;
    Ok(())
}

fn extract_archive(archive: &Path, dest_dir: &Path) -> Result<()> {
    let name_lower = archive
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    #[cfg(target_os = "windows")]
    {
        // Windows 10 1803+ / Windows 11 includes bsdtar (`tar.exe`) supporting both `.zip` and `.tar.gz`.
        let mut cmd = Command::new("tar.exe");
        cmd.arg("-xf")
            .arg(archive)
            .arg("-C")
            .arg(dest_dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        configure_no_window(&mut cmd);
        if let Ok(out) = cmd.output() {
            if out.status.success() {
                return Ok(());
            }
        }
        if name_lower.ends_with(".zip") {
            let mut ps = Command::new("powershell");
            ps.args([
                "-NoProfile",
                "-Command",
                &format!(
                    "Expand-Archive -LiteralPath '{}' -DestinationPath '{}' -Force",
                    archive.display().to_string().replace('\'', "''"),
                    dest_dir.display().to_string().replace('\'', "''"),
                ),
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
            configure_no_window(&mut ps);
            let out = ps.output().context("run PowerShell Expand-Archive")?;
            if out.status.success() {
                return Ok(());
            }
            let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
            return Err(anyhow!("failed to extract zip archive: {err}"));
        }
        return Err(anyhow!("failed to extract archive {}", archive.display()));
    }

    #[cfg(not(target_os = "windows"))]
    {
        let mut cmd = if name_lower.ends_with(".zip") {
            let mut c = Command::new("unzip");
            c.arg("-q").arg("-o").arg(archive).arg("-d").arg(dest_dir);
            c
        } else {
            let mut c = Command::new("tar");
            c.arg("-xzf").arg(archive).arg("-C").arg(dest_dir);
            c
        };
        let out = cmd
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .output()
            .context("failed to invoke archive extractor")?;
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
            return Err(anyhow!("archive extraction failed: {err}"));
        }
        Ok(())
    }
}

#[cfg(target_os = "macos")]
fn apply_staged_update(staging_dir: &Path, work_dir: &Path, current_exe: &Path) -> Result<()> {
    let pid = std::process::id();
    let app_bundle_root = current_exe
        .parent()
        .and_then(|macos| macos.parent())
        .and_then(|contents| contents.parent())
        .filter(|app| app.extension().and_then(|e| e.to_str()) == Some("app"));

    let staged_app = find_entry_named(staging_dir, "Retty.app", true);
    if let (Some(target_app), Some(src_app)) = (app_bundle_root, staged_app.as_ref()) {
        let script = format!(
            "PID={pid}\n\
             while kill -0 \"$PID\" 2>/dev/null; do sleep 0.15; done\n\
             SRC={src}\n\
             DST={dst}\n\
             BAK=\"${{DST}}.retty-bak\"\n\
             rm -rf \"$BAK\"\n\
             mv \"$DST\" \"$BAK\" && mv \"$SRC\" \"$DST\" && rm -rf \"$BAK\" || {{ [ -d \"$BAK\" ] && mv \"$BAK\" \"$DST\"; exit 1; }}\n\
             xattr -dr com.apple.quarantine \"$DST\" 2>/dev/null || true\n\
             open -n \"$DST\"\n\
             rm -rf {work}\n",
            src = sh_quote(&src_app.to_string_lossy()),
            dst = sh_quote(&target_app.to_string_lossy()),
            work = sh_quote(&work_dir.to_string_lossy()),
        );
        spawn_detached_unix_script(&script)?;
        return Ok(());
    }

    // Bare binary install (e.g. `target/release/Retty` or `~/.local/bin/Retty`)
    let src_bin = staged_app
        .as_ref()
        .map(|a| a.join("Contents/MacOS/Retty"))
        .filter(|p| p.is_file())
        .or_else(|| find_entry_named(staging_dir, "Retty", false))
        .ok_or_else(|| anyhow!("Retty binary not found in downloaded macOS archive"))?;
    let src_dylib = staged_app
        .as_ref()
        .map(|a| a.join("Contents/Frameworks/libghostty_vt.dylib"))
        .filter(|p| p.is_file())
        .or_else(|| find_entry_named(staging_dir, "libghostty_vt.dylib", false));

    let dylib_line = if let Some(ref dylib) = src_dylib {
        if let Some(dir) = current_exe.parent() {
            let dst_dylib = dir.join("libghostty_vt.dylib");
            if dst_dylib.exists() {
                format!(
                    "cp -f {} {}\n",
                    sh_quote(&dylib.to_string_lossy()),
                    sh_quote(&dst_dylib.to_string_lossy())
                )
            } else {
                String::new()
            }
        } else {
            String::new()
        }
    } else {
        String::new()
    };

    let script = format!(
        "PID={pid}\n\
         while kill -0 \"$PID\" 2>/dev/null; do sleep 0.15; done\n\
         cp -f {src} {dst}.new && chmod 755 {dst}.new && mv -f {dst}.new {dst}\n\
         {dylib_line}\
         xattr -d com.apple.quarantine {dst} 2>/dev/null || true\n\
         nohup {dst} >/dev/null 2>&1 &\n\
         rm -rf {work}\n",
        src = sh_quote(&src_bin.to_string_lossy()),
        dst = sh_quote(&current_exe.to_string_lossy()),
        work = sh_quote(&work_dir.to_string_lossy()),
    );
    spawn_detached_unix_script(&script)?;
    Ok(())
}

#[cfg(target_os = "linux")]
fn apply_staged_update(staging_dir: &Path, work_dir: &Path, current_exe: &Path) -> Result<()> {
    let pid = std::process::id();
    let src_bin = find_entry_named(staging_dir, "Retty", false)
        .ok_or_else(|| anyhow!("Retty binary not found in downloaded Linux archive"))?;
    let src_so = find_entry_named(staging_dir, "libghostty_vt.so", false);

    let so_line = if let Some(ref so) = src_so {
        if let Some(dir) = current_exe.parent() {
            let dst_so = dir.join("libghostty_vt.so");
            format!(
                "cp -f {} {}.new && chmod 755 {}.new && mv -f {}.new {}\n",
                sh_quote(&so.to_string_lossy()),
                sh_quote(&dst_so.to_string_lossy()),
                sh_quote(&dst_so.to_string_lossy()),
                sh_quote(&dst_so.to_string_lossy()),
                sh_quote(&dst_so.to_string_lossy()),
            )
        } else {
            String::new()
        }
    } else {
        String::new()
    };

    let mut icon_refresh = String::new();
    for (fname, size_dir) in [
        ("icon-512.png", "512x512"),
        ("icon-256.png", "256x256"),
        ("icon-128.png", "128x128"),
    ] {
        if let Some(icon_src) = find_entry_named(staging_dir, fname, false) {
            icon_refresh.push_str(&format!(
                "mkdir -p \"${{XDG_DATA_HOME:-$HOME/.local/share}}/icons/hicolor/{size_dir}/apps\" && \
                 cp -f {src} \"${{XDG_DATA_HOME:-$HOME/.local/share}}/icons/hicolor/{size_dir}/apps/com.retty.app.png\" 2>/dev/null || true\n",
                src = sh_quote(&icon_src.to_string_lossy()),
            ));
        }
    }
    if !icon_refresh.is_empty() {
        icon_refresh.push_str(
            "HICOLOR=\"${XDG_DATA_HOME:-$HOME/.local/share}/icons/hicolor\"\n\
             [ -f \"$HICOLOR/index.theme\" ] || ([ -f /usr/share/icons/hicolor/index.theme ] && cp -f /usr/share/icons/hicolor/index.theme \"$HICOLOR/index.theme\" 2>/dev/null || true)\n\
             for c in gtk-update-icon-cache gtk-update-icon-cache-3.0 gtk4-update-icon-cache; do command -v \"$c\" >/dev/null 2>&1 && \"$c\" -f -t \"$HICOLOR\" 2>/dev/null && break; done || true\n",
        );
    }

    let script = format!(
        "PID={pid}\n\
         while kill -0 \"$PID\" 2>/dev/null; do sleep 0.15; done\n\
         cp -f {src} {dst}.new && chmod 755 {dst}.new && mv -f {dst}.new {dst}\n\
         {so_line}\
         {icon_refresh}\
         nohup {dst} >/dev/null 2>&1 </dev/null &\n\
         rm -rf {work}\n",
        src = sh_quote(&src_bin.to_string_lossy()),
        dst = sh_quote(&current_exe.to_string_lossy()),
        work = sh_quote(&work_dir.to_string_lossy()),
    );
    spawn_detached_unix_script(&script)?;
    Ok(())
}

#[cfg(target_os = "windows")]
fn apply_staged_update(staging_dir: &Path, work_dir: &Path, current_exe: &Path) -> Result<()> {
    let pid = std::process::id();
    let src_exe = find_entry_named(staging_dir, "Retty.exe", false)
        .ok_or_else(|| anyhow!("Retty.exe not found in downloaded Windows archive"))?;
    let src_dll = find_entry_named(staging_dir, "ghostty-vt.dll", false);
    let target_dir = current_exe
        .parent()
        .ok_or_else(|| anyhow!("cannot determine target directory for Retty.exe"))?;

    let dll_copy = if let Some(ref dll) = src_dll {
        let dst_dll = target_dir.join("ghostty-vt.dll");
        format!(
            "Copy-Item -LiteralPath '{}' -Destination '{}' -Force\n",
            ps_escape(&dll.to_string_lossy()),
            ps_escape(&dst_dll.to_string_lossy()),
        )
    } else {
        String::new()
    };

    let ps_script = format!(
        "$ErrorActionPreference = 'Stop'\n\
         $pidToWait = {pid}\n\
         try {{ Wait-Process -Id $pidToWait -Timeout 30 -ErrorAction SilentlyContinue }} catch {{}}\n\
         Start-Sleep -Milliseconds 350\n\
         for ($i = 0; $i -lt 15; $i++) {{\n\
           try {{\n\
             Copy-Item -LiteralPath '{src_exe}' -Destination '{dst_exe}' -Force\n\
             {dll_copy}\
             break\n\
           }} catch {{\n\
             if ($i -eq 14) {{ throw }}\n\
             Start-Sleep -Milliseconds 250\n\
           }}\n\
         }}\n\
         Start-Process -FilePath '{dst_exe}' -WorkingDirectory '{dst_dir}'\n\
         Start-Sleep -Milliseconds 300\n\
         Remove-Item -LiteralPath '{work_dir}' -Recurse -Force -ErrorAction SilentlyContinue\n",
        src_exe = ps_escape(&src_exe.to_string_lossy()),
        dst_exe = ps_escape(&current_exe.to_string_lossy()),
        dst_dir = ps_escape(&target_dir.to_string_lossy()),
        work_dir = ps_escape(&work_dir.to_string_lossy()),
    );
    let script_path = work_dir.join("apply-update.ps1");
    fs::write(&script_path, ps_script).context("write Windows OTA updater script")?;

    let mut cmd = Command::new("powershell");
    cmd.args([
        "-NoProfile",
        "-ExecutionPolicy",
        "Bypass",
        "-File",
    ])
    .arg(&script_path)
    .stdin(Stdio::null())
    .stdout(Stdio::null())
    .stderr(Stdio::null());
    configure_no_window(&mut cmd);
    cmd.spawn().context("launch Windows OTA updater helper")?;
    Ok(())
}

#[cfg(unix)]
fn spawn_detached_unix_script(script: &str) -> Result<()> {
    let mut cmd = Command::new("/bin/sh");
    cmd.arg("-c")
        .arg(script)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    cmd.spawn().context("spawn detached OTA installer")?;
    Ok(())
}

#[cfg(unix)]
fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

#[cfg(target_os = "windows")]
fn ps_escape(s: &str) -> String {
    s.replace('\'', "''")
}

/// Recursively locate a file or directory with the given exact name (case-insensitive on Windows).
fn find_entry_named(dir: &Path, target_name: &str, want_dir: bool) -> Option<PathBuf> {
    let entries = fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        let is_dir = path.is_dir();
        if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
            let matches = if cfg!(target_os = "windows") {
                name.eq_ignore_ascii_case(target_name)
            } else {
                name == target_name
            };
            if matches && is_dir == want_dir {
                return Some(path);
            }
        }
        if is_dir {
            if let Some(found) = find_entry_named(&path, target_name, want_dir) {
                return Some(found);
            }
        }
    }
    None
}

/// Parse a standard `SHA256SUMS.txt` file and return the 64-char hex digest for `asset_name`.
pub fn parse_sha256sums(contents: &str, asset_name: &str) -> Option<String> {
    for line in contents.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let hash = parts.next()?;
        let file = parts.next()?;
        if hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            let clean_file = file
                .trim_start_matches('*')
                .trim_start_matches("./")
                .rsplit(['/', '\\'])
                .next()
                .unwrap_or(file);
            if clean_file.eq_ignore_ascii_case(asset_name) {
                return Some(hash.to_ascii_lowercase());
            }
        }
    }
    None
}

/// Pure-Rust FIPS 180-4 SHA-256 hex digest (zero extra crate dependencies).
pub fn sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
        0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
        0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
        0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
        0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
        0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
        0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
        0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
    ];

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity((data.len() + 9 + 63) & !63);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while padded.len() % 64 != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in padded.chunks_exact(64) {
        let mut w = [0u32; 64];
        for (i, word) in chunk.chunks_exact(4).enumerate() {
            w[i] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut out = String::with_capacity(64);
    for word in h {
        use std::fmt::Write;
        let _ = write!(&mut out, "{word:08x}");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_ordering_and_update_detection() {
        assert!(is_newer_version("0.1.0", "v0.1.1"));
        assert!(is_newer_version("0.1.0", "0.2.0"));
        assert!(is_newer_version("0.9.9", "v1.0.0"));
        assert!(is_newer_version("0.2.0-beta.1", "0.2.0"));
        assert!(!is_newer_version("0.2.0", "0.2.0-beta.1"));
        assert!(!is_newer_version("0.2.0", "v0.2.0"));
        assert!(!is_newer_version("0.2.1", "v0.2.0"));
    }

    #[test]
    fn pure_rust_sha256_matches_nist_vectors() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha256_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
    }

    #[test]
    fn parses_sha256sums_and_selects_platform_release_assets() {
        let sums = "\
# Retty release checksums
ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad  Retty-macos-arm64.tar.gz
248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1 *./dist/Retty-windows-x86_64.zip
e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855  Retty-linux-x86_64.tar.gz
";
        assert_eq!(
            parse_sha256sums(sums, "Retty-macos-arm64.tar.gz").as_deref(),
            Some("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad")
        );
        assert_eq!(
            parse_sha256sums(sums, "Retty-windows-x86_64.zip").as_deref(),
            Some("248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1")
        );
        assert_eq!(
            parse_sha256sums(sums, "Retty-linux-x86_64.tar.gz").as_deref(),
            Some("e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855")
        );

        let sample_release = r#"{
            "tag_name": "v0.2.0",
            "name": "Retty v0.2.0",
            "body": "- OTA updater\n- SSH password auth",
            "html_url": "https://github.com/qiudaomao/Retty/releases/tag/v0.2.0",
            "assets": [
                {
                    "name": "Retty-macos-arm64.tar.gz",
                    "url": "https://api.github.com/repos/qiudaomao/Retty/releases/assets/1",
                    "browser_download_url": "https://github.com/qiudaomao/Retty/releases/download/v0.2.0/Retty-macos-arm64.tar.gz",
                    "size": 12345678
                },
                {
                    "name": "Retty-windows-x86_64.zip",
                    "url": "https://api.github.com/repos/qiudaomao/Retty/releases/assets/2",
                    "browser_download_url": "https://github.com/qiudaomao/Retty/releases/download/v0.2.0/Retty-windows-x86_64.zip",
                    "size": 23456789
                },
                {
                    "name": "Retty-linux-x86_64.tar.gz",
                    "url": "https://api.github.com/repos/qiudaomao/Retty/releases/assets/3",
                    "browser_download_url": "https://github.com/qiudaomao/Retty/releases/download/v0.2.0/Retty-linux-x86_64.tar.gz",
                    "size": 18000000
                },
                {
                    "name": "Retty-windows-arm64.zip",
                    "url": "https://api.github.com/repos/qiudaomao/Retty/releases/assets/5",
                    "browser_download_url": "https://github.com/qiudaomao/Retty/releases/download/v0.2.0/Retty-windows-arm64.zip",
                    "size": 22000000
                },
                {
                    "name": "Retty-linux-arm64.tar.gz",
                    "url": "https://api.github.com/repos/qiudaomao/Retty/releases/assets/6",
                    "browser_download_url": "https://github.com/qiudaomao/Retty/releases/download/v0.2.0/Retty-linux-arm64.tar.gz",
                    "size": 17500000
                },
                {
                    "name": "SHA256SUMS.txt",
                    "url": "https://api.github.com/repos/qiudaomao/Retty/releases/assets/4",
                    "browser_download_url": "https://github.com/qiudaomao/Retty/releases/download/v0.2.0/SHA256SUMS.txt",
                    "size": 300
                }
            ]
        }"#;

        for (os, arch, expected_asset) in [
            ("macos", "aarch64", "Retty-macos-arm64.tar.gz"),
            ("windows", "x86_64", "Retty-windows-x86_64.zip"),
            ("windows", "aarch64", "Retty-windows-arm64.zip"),
            ("linux", "x86_64", "Retty-linux-x86_64.tar.gz"),
            ("linux", "aarch64", "Retty-linux-arm64.tar.gz"),
        ] {
            let res = parse_release_json(sample_release, "0.1.0", os, arch).unwrap();
            match res {
                UpdateCheckOutcome::Available(u) => {
                    assert_eq!(u.version, "0.2.0");
                    assert_eq!(u.asset_name, expected_asset);
                    assert!(u.sha256sums_api_url.is_some());
                }
                other => panic!("expected Available for {os}-{arch}, got {other:?}"),
            }
        }

        // Same version reports UpToDate
        assert_eq!(
            parse_release_json(sample_release, "0.2.0", "macos", "aarch64").unwrap(),
            UpdateCheckOutcome::UpToDate {
                current: "0.2.0".into(),
                latest: "0.2.0".into(),
            }
        );
    }

    #[test]
    fn normalizes_update_proxy_urls() {
        assert_eq!(normalize_proxy_url(""), None);
        assert_eq!(normalize_proxy_url("   "), None);
        assert_eq!(
            normalize_proxy_url("127.0.0.1:7890"),
            Some("http://127.0.0.1:7890".into())
        );
        assert_eq!(
            normalize_proxy_url(" http://user:pass@proxy.corp:8080 "),
            Some("http://user:pass@proxy.corp:8080".into())
        );
        assert_eq!(
            normalize_proxy_url("socks5://127.0.0.1:1080"),
            Some("socks5://127.0.0.1:1080".into())
        );
    }

    #[test]
    fn splits_bilingual_release_notes_by_language() {
        let explicit = "\
## What's Changed
- Push-driven chat updates
- Rich approval cards

---
<!-- lang:zh-CN -->

## 更新内容
- 推送式对话更新
- 更丰富的审批与 Diff 卡片

<!-- lang:end -->

**Full Changelog**: https://github.com/qiudaomao/Retty/compare/v0.1.17...v0.1.18";

        let en = select_localized_release_notes(explicit, false);
        assert!(en.contains("Push-driven chat updates"), "en={en}");
        assert!(!en.contains("推送式"), "en={en}");
        assert!(!en.contains("Full Changelog"), "en={en}");

        let zh = select_localized_release_notes(explicit, true);
        assert!(zh.contains("推送式对话更新"), "zh={zh}");
        assert!(!zh.contains("Push-driven"), "zh={zh}");
        assert!(!zh.contains("Full Changelog"), "zh={zh}");

        let hr_only = "## What's Changed\n- Fast reconnect\n\n---\n\n## 更新内容\n- 快速断网重连";
        assert_eq!(
            select_localized_release_notes(hr_only, false),
            "## What's Changed\n- Fast reconnect"
        );
        assert_eq!(
            select_localized_release_notes(hr_only, true),
            "## 更新内容\n- 快速断网重连"
        );

        let english_only = "## What's Changed\n- Bug fix";
        assert_eq!(select_localized_release_notes(english_only, true), english_only);
    }

    #[test]
    fn parses_recent_releases_list() {
        let json = r###"[
            {"tag_name":"v0.1.18","name":"Retty v0.1.18","body":"## What's Changed\n- A\n---\n<!-- lang:zh-CN -->\n## 更新内容\n- 甲","published_at":"2026-12-19T16:32:53Z","draft":false,"html_url":"https://github.com/qiudaomao/Retty/releases/tag/v0.1.18"},
            {"tag_name":"v0.1.19-draft","name":"Draft","body":"","published_at":"2026-12-20T00:00:00Z","draft":true,"html_url":""}
        ]"###;
        let list = parse_recent_releases_json(json).unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].version, "0.1.18");
        assert_eq!(list[0].published_at, "2026-12-19");
        assert_eq!(select_localized_release_notes(&list[0].notes, true), "## 更新内容\n- 甲");
    }
}
