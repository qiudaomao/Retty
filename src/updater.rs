use anyhow::{anyhow, Context, Result};
use serde::Deserialize;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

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
    /// Preferred standalone installer for manual download & install
    /// (e.g. `Retty-windows-x86_64-setup.exe` on Windows, `.flatpak` on Linux Flatpak).
    pub manual_asset_name: Option<String>,
    pub manual_asset_api_url: Option<String>,
    pub manual_asset_browser_url: Option<String>,
    pub manual_asset_size: u64,
    pub sha256sums_api_url: Option<String>,
    pub sha256sums_browser_url: Option<String>,
}

impl ReleaseUpdate {
    /// Returns `(asset_name, api_url, browser_url, size)` for manual "Download Only" installs.
    /// Prefers the platform standalone installer (e.g. Windows `-setup.exe`) and falls back to
    /// the standard OTA archive when no dedicated installer asset is present.
    pub fn preferred_manual_asset(&self) -> (&str, &str, &str, u64) {
        if let (Some(name), Some(browser_url)) = (
            self.manual_asset_name.as_deref().filter(|s| !s.is_empty()),
            self.manual_asset_browser_url
                .as_deref()
                .filter(|s| !s.is_empty()),
        ) {
            let api_url = self.manual_asset_api_url.as_deref().unwrap_or("");
            (name, api_url, browser_url, self.manual_asset_size)
        } else {
            (
                self.asset_name.as_str(),
                self.asset_api_url.as_str(),
                self.asset_browser_url.as_str(),
                self.asset_size,
            )
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DownloadedUpdate {
    pub update: ReleaseUpdate,
    pub saved_path: PathBuf,
    pub auto_opened: bool,
    pub open_error: Option<String>,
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
    DownloadingOnly(UpdateInstallStage),
    Downloaded(DownloadedUpdate),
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
    #[serde(default)]
    url: String,
    browser_download_url: String,
    #[serde(default)]
    size: u64,
}

#[derive(Deserialize)]
struct GhManifest {
    #[serde(flatten)]
    latest: GhRelease,
    #[serde(default)]
    history: Vec<GhRelease>,
}

#[derive(Clone)]
struct CachedHttpBody {
    etag: Option<String>,
    body: String,
}

fn http_etag_cache() -> &'static Mutex<HashMap<String, CachedHttpBody>> {
    static CACHE: OnceLock<Mutex<HashMap<String, CachedHttpBody>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn next_temp_hdr_path() -> PathBuf {
    static COUNTER: AtomicU64 = AtomicU64::new(1);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!("retty-curl-hdr-{}-{n}.txt", std::process::id()))
}

fn extract_header_value(headers: &str, name: &str) -> Option<String> {
    let want = name.to_ascii_lowercase();
    let mut found: Option<String> = None;
    for line in headers.lines() {
        let trimmed = line.trim();
        if let Some((k, v)) = trimmed.split_once(':') {
            if k.trim().eq_ignore_ascii_case(&want) {
                let val = v.trim();
                if !val.is_empty() {
                    found = Some(val.to_string());
                }
            }
        }
    }
    found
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

/// Preferred standalone installer filenames for manual "Download Only" installs.
pub fn installer_candidates_for(os: &str, arch: &str, flatpak: bool) -> &'static [&'static str] {
    match (os, arch) {
        ("windows", "x86_64") => &["Retty-windows-x86_64-setup.exe", "Retty-win64-setup.exe"],
        ("windows", "aarch64") => &[
            "Retty-windows-arm64-setup.exe",
            "Retty-windows-aarch64-setup.exe",
        ],
        ("linux", "x86_64") if flatpak => &["Retty-linux-x86_64.flatpak"],
        ("linux", "aarch64") if flatpak => &["Retty-linux-arm64.flatpak"],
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
    let is_github_api = url.starts_with("https://api.github.com/");
    let cached = http_etag_cache()
        .lock()
        .ok()
        .and_then(|m| m.get(url).cloned());
    let hdr_path = next_temp_hdr_path();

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
    ]);
    if is_github_api {
        cmd.args(["-H", "X-GitHub-Api-Version: 2022-11-28"]);
        if let Some(tok) = token {
            cmd.args(["-H", &format!("Authorization: Bearer {tok}")]);
        }
    }
    if let Some(ref entry) = cached {
        if let Some(ref etag) = entry.etag {
            cmd.args(["-H", &format!("If-None-Match: {etag}")]);
        }
    }
    apply_curl_network_flags(&mut cmd, ignore_tls_errors, proxy);
    cmd.arg("-D")
        .arg(&hdr_path)
        .args(["-w", "\n%{http_code}", url])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    configure_no_window(&mut cmd);
    let out = cmd
        .output()
        .with_context(|| format!("failed to invoke {} for GitHub update check", curl_bin()));
    let hdr_text = fs::read_to_string(&hdr_path).unwrap_or_default();
    let _ = fs::remove_file(&hdr_path);

    let out = out?;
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
    if status == 304 {
        if let Some(entry) = cached {
            return Ok((200, entry.body));
        }
    }
    if status == 200 {
        let etag = extract_header_value(&hdr_text, "etag");
        if etag.is_some() {
            if let Ok(mut map) = http_etag_cache().lock() {
                if map.len() > 32 {
                    map.clear();
                }
                map.insert(
                    url.to_string(),
                    CachedHttpBody {
                        etag,
                        body: body.to_string(),
                    },
                );
            }
        }
    }
    Ok((status, body.to_string()))
}

fn curl_resolve_latest_tag(
    repo: &str,
    ignore_tls_errors: bool,
    proxy: Option<&str>,
) -> Result<Option<String>> {
    let url = format!("https://github.com/{repo}/releases/latest");
    let mut cmd = Command::new(curl_bin());
    cmd.args([
        "-sS",
        "-I",
        "--connect-timeout",
        "10",
        "--max-time",
        "20",
        "-H",
        &format!("User-Agent: Retty/{CURRENT_VERSION}"),
    ]);
    apply_curl_network_flags(&mut cmd, ignore_tls_errors, proxy);
    cmd.arg(&url)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    configure_no_window(&mut cmd);
    let out = cmd.output()?;
    if !out.status.success() {
        return Ok(None);
    }
    let headers = String::from_utf8_lossy(&out.stdout);
    let loc = extract_header_value(&headers, "location");
    Ok(loc.as_deref().and_then(extract_tag_from_redirect_location))
}

fn curl_head_ok(url: &str, ignore_tls_errors: bool, proxy: Option<&str>) -> bool {
    let mut cmd = Command::new(curl_bin());
    cmd.args([
        "-fsSIL",
        "--connect-timeout",
        "10",
        "--max-time",
        "20",
        "-H",
        &format!("User-Agent: Retty/{CURRENT_VERSION}"),
    ]);
    apply_curl_network_flags(&mut cmd, ignore_tls_errors, proxy);
    cmd.arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    configure_no_window(&mut cmd);
    cmd.status().map(|s| s.success()).unwrap_or(false)
}

/// Extract a release tag name from a GitHub `/releases/latest` redirect `Location` URL,
/// e.g. `"https://github.com/qiudaomao/Retty/releases/tag/v0.1.30"` -> `Some("v0.1.30")`.
pub fn extract_tag_from_redirect_location(location: &str) -> Option<String> {
    let trimmed = location.trim();
    let idx = trimmed.find("/releases/tag/")?;
    let after = &trimmed[idx + "/releases/tag/".len()..];
    let raw = after
        .split(['?', '#', '/'])
        .next()
        .unwrap_or("")
        .trim();
    if raw.is_empty() {
        None
    } else {
        Some(percent_decode_simple(raw))
    }
}

fn percent_decode_simple(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex_str) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                if let Ok(b) = u8::from_str_radix(hex_str, 16) {
                    out.push(b);
                    i += 3;
                    continue;
                }
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn curl_download_file(
    url: &str,
    accept: &str,
    token: Option<&str>,
    dest: &Path,
    ignore_tls_errors: bool,
    proxy: Option<&str>,
) -> Result<()> {
    let is_github_api = url.starts_with("https://api.github.com/");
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
    if is_github_api {
        if let Some(tok) = token {
            cmd.args(["-H", &format!("Authorization: Bearer {tok}")]);
        }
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

    let manual_candidates = installer_candidates_for(os, arch, os == "linux" && is_flatpak());
    let manual_matched = manual_candidates
        .iter()
        .find_map(|&want| rel.assets.iter().find(|a| a.name.eq_ignore_ascii_case(want)))
        .or_else(|| {
            if os == "windows" {
                let arch_kw = if arch == "aarch64" { "arm64" } else { "x86_64" };
                rel.assets.iter().find(|a| {
                    let lower = a.name.to_ascii_lowercase();
                    lower.contains("windows")
                        && lower.contains(arch_kw)
                        && lower.ends_with("-setup.exe")
                })
            } else {
                None
            }
        });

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
        manual_asset_name: manual_matched.map(|a| a.name.clone()),
        manual_asset_api_url: manual_matched.map(|a| a.url.clone()),
        manual_asset_browser_url: manual_matched.map(|a| a.browser_download_url.clone()),
        manual_asset_size: manual_matched.map(|a| a.size).unwrap_or(0),
        sha256sums_api_url: sha_asset.map(|a| a.url.clone()),
        sha256sums_browser_url: sha_asset.map(|a| a.browser_download_url.clone()),
    }))
}

fn sha256sums_asset_names(sums_text: &str) -> Vec<String> {
    let mut names = Vec::new();
    for line in sums_text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let Some(hash) = parts.next() else { continue };
        let Some(file) = parts.next() else { continue };
        if hash.len() == 64 && hash.chars().all(|c| c.is_ascii_hexdigit()) {
            let cleaned = file.trim_start_matches('*').trim_start_matches("./");
            if !cleaned.is_empty() {
                names.push(cleaned.to_string());
            }
        }
    }
    names
}

/// Query GitHub Releases for the latest version of `repo` (e.g. `"qiudaomao/Retty"`).
///
/// Uses a 3-tier strategy to avoid anonymous `api.github.com` 403 rate limits:
/// 1. Static release manifest `https://github.com/{repo}/releases/latest/download/latest.json`
/// 2. Static web redirect `https://github.com/{repo}/releases/latest` + `SHA256SUMS.txt` + `releases.atom`
/// 3. Fallback to `https://api.github.com/repos/{repo}/releases/latest` (supports private repos with token).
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
    let os = std::env::consts::OS;
    let arch = std::env::consts::ARCH;

    // Tier 1: Static CDN manifest (`latest.json` uploaded with release — zero API rate limit)
    let manifest_url = format!("https://github.com/{repo}/releases/latest/download/latest.json");
    if let Ok((200, body)) = curl_get_text(&manifest_url, "application/json", None, ignore_tls_errors, proxy) {
        if let Ok(outcome) = parse_release_json(&body, CURRENT_VERSION, os, arch) {
            return Ok(outcome);
        }
    }

    // Tier 2: Zero-API static redirect + SHA256SUMS.txt + releases.atom
    if let Ok(Some(tag)) = curl_resolve_latest_tag(repo, ignore_tls_errors, proxy) {
        let latest_clean = tag.trim_start_matches(['v', 'V']).to_string();
        if !is_newer_version(CURRENT_VERSION, &tag) {
            return Ok(UpdateCheckOutcome::UpToDate {
                current: CURRENT_VERSION.to_string(),
                latest: latest_clean,
            });
        }

        let sums_url = format!("https://github.com/{repo}/releases/download/{tag}/SHA256SUMS.txt");
        let sums_res = curl_get_text(&sums_url, "text/plain", None, ignore_tls_errors, proxy).ok();
        let has_sums = sums_res.as_ref().is_some_and(|(code, _)| *code == 200);
        let sums_names: Vec<String> = sums_res
            .as_ref()
            .filter(|(code, _)| *code == 200)
            .map(|(_, text)| sha256sums_asset_names(text))
            .unwrap_or_default();

        let candidates = asset_candidates_for(os, arch);
        let matched_name = candidates
            .iter()
            .find_map(|&want| sums_names.iter().find(|n| n.eq_ignore_ascii_case(want)).cloned())
            .or_else(|| {
                let ext = if os == "windows" { ".zip" } else { ".tar.gz" };
                sums_names
                    .iter()
                    .find(|n| {
                        let low = n.to_ascii_lowercase();
                        low.contains(os) && low.ends_with(ext)
                    })
                    .cloned()
            })
            .or_else(|| {
                candidates.iter().find_map(|&want| {
                    let probe_url =
                        format!("https://github.com/{repo}/releases/download/{tag}/{want}");
                    curl_head_ok(&probe_url, ignore_tls_errors, proxy).then(|| want.to_string())
                })
            });

        if let Some(asset_name) = matched_name {
            let manual_candidates = installer_candidates_for(os, arch, is_flatpak());
            let manual_asset_name = manual_candidates
                .iter()
                .find_map(|&want| sums_names.iter().find(|n| n.eq_ignore_ascii_case(want)).cloned())
                .or_else(|| {
                    if sums_names.is_empty() {
                        manual_candidates.iter().find_map(|&want| {
                            let probe_url =
                                format!("https://github.com/{repo}/releases/download/{tag}/{want}");
                            curl_head_ok(&probe_url, ignore_tls_errors, proxy)
                                .then(|| want.to_string())
                        })
                    } else {
                        None
                    }
                });
            let manual_asset_browser_url = manual_asset_name
                .as_ref()
                .map(|m| format!("https://github.com/{repo}/releases/download/{tag}/{m}"));

            let atom_url = format!("https://github.com/{repo}/releases.atom");
            let atom_entry = curl_get_text(&atom_url, "application/atom+xml,text/xml", None, ignore_tls_errors, proxy)
                .ok()
                .filter(|(code, _)| *code == 200)
                .and_then(|(_, xml)| {
                    parse_releases_atom(&xml, 10)
                        .into_iter()
                        .find(|e| e.tag_name.eq_ignore_ascii_case(&tag))
                });
            let (release_name, notes) = match atom_entry {
                Some(e) => (e.release_name, e.notes),
                None => (format!("Retty {tag}"), String::new()),
            };
            return Ok(UpdateCheckOutcome::Available(ReleaseUpdate {
                version: latest_clean,
                tag_name: tag.clone(),
                release_name,
                notes,
                html_url: format!("https://github.com/{repo}/releases/tag/{tag}"),
                asset_browser_url: format!(
                    "https://github.com/{repo}/releases/download/{tag}/{asset_name}"
                ),
                asset_name,
                asset_api_url: String::new(),
                asset_size: 0,
                manual_asset_name,
                manual_asset_api_url: None,
                manual_asset_browser_url,
                manual_asset_size: 0,
                sha256sums_api_url: None,
                sha256sums_browser_url: has_sums.then_some(sums_url),
            }));
        }
    }

    // Tier 3: Fallback to GitHub REST API (supports private repos with token)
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
        200 => parse_release_json(&body, CURRENT_VERSION, os, arch),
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

fn gh_releases_to_history(releases: Vec<GhRelease>) -> Vec<ReleaseHistoryEntry> {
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
    out
}

pub fn parse_recent_releases_json(json_body: &str) -> Result<Vec<ReleaseHistoryEntry>> {
    let releases: Vec<GhRelease> =
        serde_json::from_str(json_body).context("failed to parse GitHub releases list JSON")?;
    Ok(gh_releases_to_history(releases))
}

/// Parse the `history` array from a static `latest.json` release manifest.
pub fn parse_manifest_history_json(json_body: &str) -> Result<Vec<ReleaseHistoryEntry>> {
    let manifest: GhManifest =
        serde_json::from_str(json_body).context("failed to parse static latest.json manifest")?;
    if !manifest.history.is_empty() {
        Ok(gh_releases_to_history(manifest.history))
    } else {
        Ok(gh_releases_to_history(vec![manifest.latest]))
    }
}

fn xml_unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        rest = &rest[amp + 1..];
        if let Some(semi) = rest.find(';') {
            let ent = &rest[..semi];
            let decoded = match ent {
                "amp" => Some("&".to_string()),
                "lt" => Some("<".to_string()),
                "gt" => Some(">".to_string()),
                "quot" => Some("\"".to_string()),
                "apos" => Some("'".to_string()),
                "nbsp" => Some(" ".to_string()),
                _ if ent.starts_with("#x") || ent.starts_with("#X") => {
                    u32::from_str_radix(&ent[2..], 16)
                        .ok()
                        .and_then(char::from_u32)
                        .map(|c| c.to_string())
                }
                _ if ent.starts_with('#') => ent[1..]
                    .parse::<u32>()
                    .ok()
                    .and_then(char::from_u32)
                    .map(|c| c.to_string()),
                _ => None,
            };
            if let Some(ch) = decoded {
                out.push_str(&ch);
                rest = &rest[semi + 1..];
                continue;
            }
        }
        out.push('&');
    }
    out.push_str(rest);
    out
}

/// Convert GitHub's simple release HTML (from `releases.atom`) back into clean Markdown.
pub fn html_to_markdown(raw_html: &str) -> String {
    let mut out = String::with_capacity(raw_html.len());
    let mut i = 0;
    let bytes = raw_html.as_bytes();
    let mut in_pre = false;
    let mut link_href: Option<String> = None;

    while i < bytes.len() {
        if bytes[i] == b'<' {
            if let Some(gt_rel) = raw_html[i + 1..].find('>') {
                let tag_raw = raw_html[i + 1..i + 1 + gt_rel].trim();
                let closing = tag_raw.starts_with('/');
                let body = tag_raw.trim_start_matches('/').trim_end_matches('/').trim();
                let name = body
                    .split_whitespace()
                    .next()
                    .unwrap_or("")
                    .to_ascii_lowercase();
                match (closing, name.as_str()) {
                    (false, "h1") => out.push_str("\n\n# "),
                    (false, "h2") => out.push_str("\n\n## "),
                    (false, "h3") => out.push_str("\n\n### "),
                    (false, "h4") => out.push_str("\n\n#### "),
                    (false, "h5") | (false, "h6") => out.push_str("\n\n#### "),
                    (true, "h1" | "h2" | "h3" | "h4" | "h5" | "h6") => out.push('\n'),
                    (false, "p") => out.push_str("\n\n"),
                    (true, "p") => out.push('\n'),
                    (false, "br") => out.push('\n'),
                    (false, "hr") => out.push_str("\n\n---\n\n"),
                    (false, "li") => out.push_str("\n- "),
                    (true, "ul" | "ol") => out.push('\n'),
                    (false, "blockquote") => out.push_str("\n> "),
                    (true, "blockquote") => out.push('\n'),
                    (false, "strong" | "b") => out.push_str("**"),
                    (true, "strong" | "b") => out.push_str("**"),
                    (false, "em" | "i") => out.push('*'),
                    (true, "em" | "i") => out.push('*'),
                    (false, "pre") => {
                        in_pre = true;
                        out.push_str("\n```\n");
                    }
                    (true, "pre") => {
                        in_pre = false;
                        out.push_str("\n```\n");
                    }
                    (false, "code") if !in_pre => out.push('`'),
                    (true, "code") if !in_pre => out.push('`'),
                    (false, "a") => {
                        if let Some(href) = extract_xml_attr(body, "href") {
                            link_href = Some(xml_unescape(&href));
                            out.push('[');
                        }
                    }
                    (true, "a") => {
                        if let Some(href) = link_href.take() {
                            out.push_str("](");
                            out.push_str(&href);
                            out.push(')');
                        }
                    }
                    _ => {}
                }
                i = i + 1 + gt_rel + 1;
                continue;
            }
        }
        let next_lt = raw_html[i..]
            .find('<')
            .map(|r| i + r)
            .unwrap_or(raw_html.len());
        let chunk = xml_unescape(&raw_html[i..next_lt]);
        if in_pre {
            out.push_str(&chunk);
        } else {
            let trimmed = chunk.replace("\r\n", "\n");
            if trimmed.trim().is_empty() {
                if !out.ends_with('\n') && !out.ends_with(' ') && !out.is_empty() {
                    out.push(' ');
                }
            } else {
                out.push_str(&trimmed);
            }
        }
        i = next_lt;
    }

    // Collapse runs of 3+ blank lines and clean trailing spaces
    let mut lines: Vec<String> = Vec::new();
    let mut prev_blank = true;
    for raw_line in out.lines() {
        let line = raw_line.trim_end();
        if line.is_empty() {
            if !prev_blank {
                lines.push(String::new());
                prev_blank = true;
            }
        } else {
            lines.push(line.to_string());
            prev_blank = false;
        }
    }
    while lines.last().is_some_and(|l| l.is_empty()) {
        lines.pop();
    }
    lines.join("\n")
}

fn extract_xml_attr(tag_body: &str, attr: &str) -> Option<String> {
    for quote in ['"', '\''] {
        let pat = format!("{attr}={quote}");
        if let Some(pos) = tag_body.find(&pat) {
            let after = &tag_body[pos + pat.len()..];
            if let Some(end) = after.find(quote) {
                return Some(after[..end].to_string());
            }
        }
    }
    None
}

fn extract_xml_tag_text(block: &str, tag: &str) -> Option<String> {
    let open_prefix = format!("<{tag}");
    let start = block.find(&open_prefix)?;
    let after_open = &block[start + open_prefix.len()..];
    let gt = after_open.find('>')?;
    let body_start = &after_open[gt + 1..];
    let close = format!("</{tag}>");
    let end = body_start.find(&close)?;
    Some(body_start[..end].to_string())
}

/// Parse GitHub's public `releases.atom` XML feed into [`ReleaseHistoryEntry`] items.
pub fn parse_releases_atom(xml: &str, limit: usize) -> Vec<ReleaseHistoryEntry> {
    let mut out = Vec::new();
    let mut rest = xml;
    while let Some(entry_start) = rest.find("<entry>") {
        let after_start = &rest[entry_start + "<entry>".len()..];
        let Some(entry_end) = after_start.find("</entry>") else {
            break;
        };
        let entry = &after_start[..entry_end];
        rest = &after_start[entry_end + "</entry>".len()..];

        let html_url = entry
            .find("<link ")
            .and_then(|p| {
                let sub = &entry[p..];
                let end = sub.find('>')?;
                extract_xml_attr(&sub[..end], "href")
            })
            .map(|u| xml_unescape(&u))
            .unwrap_or_default();

        let tag_name = extract_tag_from_redirect_location(&html_url).or_else(|| {
            extract_xml_tag_text(entry, "id")
                .and_then(|id| id.rsplit('/').next().map(|s| s.trim().to_string()))
                .filter(|s| !s.is_empty())
        });
        let Some(tag_name) = tag_name else { continue };
        let version = tag_name.trim_start_matches(['v', 'V']).to_string();
        let release_name = extract_xml_tag_text(entry, "title")
            .map(|t| xml_unescape(t.trim()))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| tag_name.clone());
        let published_at = extract_xml_tag_text(entry, "updated")
            .and_then(|u| u.trim().split('T').next().map(String::from))
            .unwrap_or_default();
        let notes = extract_xml_tag_text(entry, "content")
            .map(|c| {
                let unescaped = xml_unescape(&c);
                html_to_markdown(&unescaped)
            })
            .unwrap_or_default();

        out.push(ReleaseHistoryEntry {
            version,
            tag_name,
            release_name,
            notes,
            published_at,
            html_url,
        });
        if out.len() >= limit {
            break;
        }
    }
    out
}

/// Fetch recent published GitHub releases for `repo` (e.g. `"qiudaomao/Retty"`).
///
/// Uses the same 3-tier zero-API-quota strategy:
/// 1. Static `latest.json` (`history` array with raw bilingual Markdown)
/// 2. Public `releases.atom` feed (converted cleanly to Markdown)
/// 3. Fallback to `api.github.com/repos/{repo}/releases` (supports private repos with token).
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

    // Tier 1: Static `latest.json` manifest
    let manifest_url = format!("https://github.com/{repo}/releases/latest/download/latest.json");
    if let Ok((200, body)) =
        curl_get_text(&manifest_url, "application/json", None, ignore_tls_errors, proxy)
    {
        if let Ok(mut list) = parse_manifest_history_json(&body) {
            if !list.is_empty() {
                list.truncate(per_page);
                return Ok(list);
            }
        }
    }

    // Tier 2: Public GitHub `releases.atom` feed (no API rate limit)
    let atom_url = format!("https://github.com/{repo}/releases.atom");
    if let Ok((200, xml)) = curl_get_text(
        &atom_url,
        "application/atom+xml,text/xml",
        None,
        ignore_tls_errors,
        proxy,
    ) {
        let list = parse_releases_atom(&xml, per_page);
        if !list.is_empty() {
            return Ok(list);
        }
    }

    // Tier 3: Fallback to GitHub REST API (supports private repos with token)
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

    // 1. Download archive (use GitHub API asset URL + octet-stream only when token AND api URL are present)
    on_progress(UpdateInstallStage::Downloading);
    let use_api_asset = token.is_some() && !update.asset_api_url.is_empty();
    let (dl_url, dl_accept, dl_token) = if use_api_asset {
        (update.asset_api_url.as_str(), "application/octet-stream", token.as_deref())
    } else {
        (update.asset_browser_url.as_str(), "*/*", None)
    };
    curl_download_file(
        dl_url,
        dl_accept,
        dl_token,
        &archive_path,
        ignore_tls_errors,
        proxy,
    )
        .with_context(|| format!("downloading {}", update.asset_name))?;

    // 2. Verify SHA-256 if SHA256SUMS.txt is published with the release
    let sha_choice: Option<(&str, &str, Option<&str>)> =
        if token.is_some() && update.sha256sums_api_url.as_deref().is_some_and(|s| !s.is_empty()) {
            update
                .sha256sums_api_url
                .as_deref()
                .map(|u| (u, "application/octet-stream", token.as_deref()))
        } else {
            update
                .sha256sums_browser_url
                .as_deref()
                .filter(|s| !s.is_empty())
                .map(|u| (u, "text/plain", None))
        };
    if let Some((sum_url, sum_accept, sum_token)) = sha_choice {
        on_progress(UpdateInstallStage::Verifying);
        let (code, sums_text) = curl_get_text(
            sum_url,
            sum_accept,
            sum_token,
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

/// User Downloads directory used for manual "Download Only" update packages.
pub fn manual_download_dir() -> PathBuf {
    dirs::download_dir()
        .or_else(dirs::home_dir)
        .unwrap_or_else(std::env::temp_dir)
}

/// Build a readable version-tagged filename for manual downloads while keeping original
/// asset extensions intact (e.g. `Retty-windows-x86_64-setup.exe` + `v0.1.32` ->
/// `Retty-v0.1.32-windows-x86_64-setup.exe`).
pub fn versioned_download_filename(asset_name: &str, tag_name: &str) -> String {
    let base = asset_name
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(asset_name)
        .trim();
    let safe_base: String = base
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            _ => c,
        })
        .collect();
    let base_name = if safe_base.is_empty() {
        "Retty-update".to_string()
    } else {
        safe_base
    };

    let raw_tag = tag_name.trim();
    if raw_tag.is_empty() {
        return base_name;
    }
    let clean_ver = raw_tag.trim_start_matches(['v', 'V']);
    let tag_display = if raw_tag.starts_with(['v', 'V']) {
        format!("v{clean_ver}")
    } else {
        format!("v{raw_tag}")
    };
    let lower_base = base_name.to_ascii_lowercase();
    if (!clean_ver.is_empty() && lower_base.contains(&clean_ver.to_ascii_lowercase()))
        || lower_base.contains(&tag_display.to_ascii_lowercase())
    {
        return base_name;
    }
    if lower_base.starts_with("retty-") && base_name.len() > 6 {
        format!("Retty-{tag_display}-{}", &base_name[6..])
    } else {
        format!("{tag_display}-{base_name}")
    }
}

fn split_filename_stem_and_ext(filename: &str) -> (&str, &str) {
    let lower = filename.to_ascii_lowercase();
    for compound in [".tar.gz", ".tar.xz", ".tar.bz2", ".tar.zst"] {
        if lower.ends_with(compound) && filename.len() > compound.len() {
            let cut = filename.len() - compound.len();
            return (&filename[..cut], &filename[cut..]);
        }
    }
    if let Some(dot) = filename.rfind('.') {
        if dot > 0 {
            return (&filename[..dot], &filename[dot..]);
        }
    }
    (filename, "")
}

/// Resolve a writable destination path in `dir` for `filename`.
/// Removes an existing file of the same name when writable; if it is locked (e.g. an open
/// installer on Windows), appends ` (1)`, ` (2)`, ... before the extension.
fn resolve_writable_dest_path(dir: &Path, filename: &str) -> PathBuf {
    let primary = dir.join(filename);
    if !primary.exists() || fs::remove_file(&primary).is_ok() {
        return primary;
    }
    let (stem, ext) = split_filename_stem_and_ext(filename);
    for n in 1..=99 {
        let candidate = dir.join(format!("{stem} ({n}){ext}"));
        if !candidate.exists() || fs::remove_file(&candidate).is_ok() {
            return candidate;
        }
    }
    dir.join(format!("{stem}-{}{ext}", std::process::id()))
}

/// Download the preferred manual installer (or archive fallback) into the user's Downloads
/// directory and verify its SHA-256 checksum without executing any self-modification scripts.
pub fn download_update_only(
    update: &ReleaseUpdate,
    config_token: Option<&str>,
    ignore_tls_errors: bool,
    proxy: Option<&str>,
    on_progress: impl Fn(UpdateInstallStage),
) -> Result<PathBuf> {
    let token = resolve_github_token(config_token);
    let (asset_name, api_url, browser_url, _) = update.preferred_manual_asset();
    let download_dir = manual_download_dir();
    fs::create_dir_all(&download_dir).context("create Downloads directory")?;

    let final_name = versioned_download_filename(asset_name, &update.tag_name);
    let part_path = download_dir.join(format!(".{final_name}.part.{}", std::process::id()));
    let _ = fs::remove_file(&part_path);

    // 1. Download installer / package
    on_progress(UpdateInstallStage::Downloading);
    let use_api_asset = token.is_some() && !api_url.is_empty();
    let (dl_url, dl_accept, dl_token) = if use_api_asset {
        (api_url, "application/octet-stream", token.as_deref())
    } else {
        (browser_url, "*/*", None)
    };
    if let Err(err) = curl_download_file(
        dl_url,
        dl_accept,
        dl_token,
        &part_path,
        ignore_tls_errors,
        proxy,
    )
    .with_context(|| format!("downloading {asset_name}"))
    {
        let _ = fs::remove_file(&part_path);
        return Err(err);
    }

    // 2. Verify SHA-256 against SHA256SUMS.txt using the original release asset name
    let sha_choice: Option<(&str, &str, Option<&str>)> =
        if token.is_some() && update.sha256sums_api_url.as_deref().is_some_and(|s| !s.is_empty()) {
            update
                .sha256sums_api_url
                .as_deref()
                .map(|u| (u, "application/octet-stream", token.as_deref()))
        } else {
            update
                .sha256sums_browser_url
                .as_deref()
                .filter(|s| !s.is_empty())
                .map(|u| (u, "text/plain", None))
        };
    if let Some((sum_url, sum_accept, sum_token)) = sha_choice {
        on_progress(UpdateInstallStage::Verifying);
        if let Ok((200, sums_text)) = curl_get_text(
            sum_url,
            sum_accept,
            sum_token,
            ignore_tls_errors,
            proxy,
        ) {
            if let Some(expected_hex) = parse_sha256sums(&sums_text, asset_name) {
                let bytes = match fs::read(&part_path) {
                    Ok(b) => b,
                    Err(e) => {
                        let _ = fs::remove_file(&part_path);
                        return Err(anyhow!(e).context("read downloaded installer for checksum"));
                    }
                };
                let actual_hex = sha256_hex(&bytes);
                if !actual_hex.eq_ignore_ascii_case(&expected_hex) {
                    let _ = fs::remove_file(&part_path);
                    return Err(anyhow!(
                        "SHA-256 checksum mismatch for {asset_name} (expected {expected_hex}, got {actual_hex})"
                    ));
                }
            }
        }
    }

    // 3. Move verified file into final Downloads path
    let dest_path = resolve_writable_dest_path(&download_dir, &final_name);
    if fs::rename(&part_path, &dest_path).is_err() {
        fs::copy(&part_path, &dest_path)
            .with_context(|| format!("save downloaded update to {}", dest_path.display()))?;
        let _ = fs::remove_file(&part_path);
    }
    Ok(dest_path)
}

/// Ask the OS shell to open a downloaded update file so the user can proceed with installation
/// (no PowerShell, no `cmd.exe`, no self-modifying scripts).
pub fn open_downloaded_file(path: &Path) -> Result<()> {
    if !path.exists() {
        return Err(anyhow!("Downloaded file no longer exists: {}", path.display()));
    }

    #[cfg(target_os = "windows")]
    {
        Command::new("explorer.exe")
            .arg(path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .with_context(|| format!("open {} via Windows Explorer", path.display()))?;
        Ok(())
    }

    #[cfg(target_os = "macos")]
    {
        Command::new("open")
            .arg(path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .with_context(|| format!("open {} via macOS open", path.display()))?;
        Ok(())
    }

    #[cfg(target_os = "linux")]
    {
        Command::new("xdg-open")
            .arg(path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .with_context(|| format!("open {} via xdg-open", path.display()))?;
        Ok(())
    }

    #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
    {
        Err(anyhow!("Opening files is not supported on this platform"))
    }
}

/// Reveal a downloaded update file in the system file manager (selecting it on Windows/macOS).
pub fn reveal_in_file_manager(path: &Path) -> Result<()> {
    let target = if path.exists() {
        path
    } else if let Some(parent) = path.parent().filter(|p| p.exists()) {
        parent
    } else {
        return Err(anyhow!("Downloaded path does not exist: {}", path.display()));
    };

    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        let mut cmd = Command::new("explorer.exe");
        if target.is_file() {
            cmd.raw_arg(format!("/select,\"{}\"", target.display()));
        } else {
            cmd.arg(target);
        }
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .with_context(|| format!("reveal {} in Windows Explorer", target.display()))?;
        Ok(())
    }

    #[cfg(target_os = "macos")]
    {
        let mut cmd = Command::new("open");
        if target.is_file() {
            cmd.arg("-R").arg(target);
        } else {
            cmd.arg(target);
        }
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .with_context(|| format!("reveal {} in Finder", target.display()))?;
        Ok(())
    }

    #[cfg(target_os = "linux")]
    {
        let dir = if target.is_dir() {
            target
        } else {
            target.parent().unwrap_or(target)
        };
        Command::new("xdg-open")
            .arg(dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .with_context(|| format!("open {} in file manager", dir.display()))?;
        Ok(())
    }

    #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
    {
        Err(anyhow!("Revealing files is not supported on this platform"))
    }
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

    #[test]
    fn parses_static_latest_manifest_for_update_and_history() {
        let manifest = r####"{
            "version": "0.2.1",
            "tag_name": "v0.2.1",
            "name": "Retty v0.2.1",
            "published_at": "2026-12-22T12:00:00Z",
            "html_url": "https://github.com/qiudaomao/Retty/releases/tag/v0.2.1",
            "body": "### What's New\n- Static manifest\n---\n### 更新内容\n- 静态更新清单",
            "assets": [
                {
                    "name": "Retty-macos-arm64.tar.gz",
                    "browser_download_url": "https://github.com/qiudaomao/Retty/releases/download/v0.2.1/Retty-macos-arm64.tar.gz",
                    "size": 987654
                },
                {
                    "name": "SHA256SUMS.txt",
                    "browser_download_url": "https://github.com/qiudaomao/Retty/releases/download/v0.2.1/SHA256SUMS.txt",
                    "size": 256
                }
            ],
            "history": [
                {
                    "tag_name": "v0.2.1",
                    "name": "Retty v0.2.1",
                    "body": "### What's New\n- Static manifest\n---\n### 更新内容\n- 静态更新清单",
                    "published_at": "2026-12-22T12:00:00Z",
                    "html_url": "https://github.com/qiudaomao/Retty/releases/tag/v0.2.1"
                },
                {
                    "tag_name": "v0.2.0",
                    "name": "Retty v0.2.0",
                    "body": "Prev notes",
                    "published_at": "2026-12-21T10:00:00Z",
                    "html_url": "https://github.com/qiudaomao/Retty/releases/tag/v0.2.0"
                }
            ]
        }"####;

        let outcome = parse_release_json(manifest, "0.2.0", "macos", "aarch64").unwrap();
        match outcome {
            UpdateCheckOutcome::Available(u) => {
                assert_eq!(u.version, "0.2.1");
                assert_eq!(u.asset_name, "Retty-macos-arm64.tar.gz");
                assert!(u.asset_api_url.is_empty());
                assert!(u.sha256sums_browser_url.as_deref().unwrap().ends_with("SHA256SUMS.txt"));
            }
            other => panic!("expected Available, got {other:?}"),
        }

        let hist = parse_manifest_history_json(manifest).unwrap();
        assert_eq!(hist.len(), 2);
        assert_eq!(hist[0].version, "0.2.1");
        assert_eq!(hist[1].version, "0.2.0");
    }

    #[test]
    fn parses_github_releases_atom_and_converts_bilingual_html_to_markdown() {
        let atom = r#"<?xml version="1.0" encoding="UTF-8"?>
<feed xmlns="http://www.w3.org/2005/Atom">
  <entry>
    <id>tag:github.com,2008:Repository/1/v0.1.30</id>
    <updated>2026-12-21T22:46:39Z</updated>
    <link rel="alternate" type="text/html" href="https://github.com/qiudaomao/Retty/releases/tag/v0.1.30"/>
    <title>Retty v0.1.30</title>
    <content type="html">&lt;h3&gt;What&#39;s New&lt;/h3&gt;
&lt;ul&gt;
&lt;li&gt;&lt;strong&gt;Feature A&lt;/strong&gt;: Uses &lt;code&gt;latest.json&lt;/code&gt;.&lt;/li&gt;
&lt;/ul&gt;
&lt;hr&gt;
&lt;h3&gt;更新内容&lt;/h3&gt;
&lt;ul&gt;
&lt;li&gt;&lt;strong&gt;功能甲&lt;/strong&gt;：使用 &lt;code&gt;latest.json&lt;/code&gt; 避免限流。&lt;/li&gt;
&lt;/ul&gt;</content>
  </entry>
</feed>"#;
        let entries = parse_releases_atom(atom, 10);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].tag_name, "v0.1.30");
        assert_eq!(entries[0].version, "0.1.30");
        assert_eq!(entries[0].published_at, "2026-12-21");
        let en = select_localized_release_notes(&entries[0].notes, false);
        let zh = select_localized_release_notes(&entries[0].notes, true);
        assert!(en.contains("**Feature A**"), "en={en}");
        assert!(en.contains("`latest.json`"), "en={en}");
        assert!(!en.contains("功能甲"), "en={en}");
        assert!(zh.contains("**功能甲**"), "zh={zh}");
        assert!(zh.contains("`latest.json`"), "zh={zh}");
        assert!(!zh.contains("Feature A"), "zh={zh}");
    }

    #[test]
    fn selects_manual_setup_installer_for_windows_and_falls_back_cleanly() {
        let with_setup = r#"{
            "tag_name": "v0.1.32",
            "name": "Retty v0.1.32",
            "body": "notes",
            "html_url": "https://github.com/qiudaomao/Retty/releases/tag/v0.1.32",
            "assets": [
                {
                    "name": "Retty-windows-x86_64.zip",
                    "browser_download_url": "https://github.com/qiudaomao/Retty/releases/download/v0.1.32/Retty-windows-x86_64.zip",
                    "size": 15000000
                },
                {
                    "name": "Retty-windows-x86_64-setup.exe",
                    "browser_download_url": "https://github.com/qiudaomao/Retty/releases/download/v0.1.32/Retty-windows-x86_64-setup.exe",
                    "size": 14000000
                },
                {
                    "name": "Retty-windows-arm64.zip",
                    "browser_download_url": "https://github.com/qiudaomao/Retty/releases/download/v0.1.32/Retty-windows-arm64.zip",
                    "size": 14500000
                },
                {
                    "name": "Retty-windows-arm64-setup.exe",
                    "browser_download_url": "https://github.com/qiudaomao/Retty/releases/download/v0.1.32/Retty-windows-arm64-setup.exe",
                    "size": 13500000
                },
                {
                    "name": "Retty-macos-arm64.tar.gz",
                    "browser_download_url": "https://github.com/qiudaomao/Retty/releases/download/v0.1.32/Retty-macos-arm64.tar.gz",
                    "size": 12000000
                }
            ]
        }"#;

        match parse_release_json(with_setup, "0.1.31", "windows", "x86_64").unwrap() {
            UpdateCheckOutcome::Available(u) => {
                assert_eq!(u.asset_name, "Retty-windows-x86_64.zip");
                assert_eq!(
                    u.manual_asset_name.as_deref(),
                    Some("Retty-windows-x86_64-setup.exe")
                );
                let (m_name, _, m_url, m_sz) = u.preferred_manual_asset();
                assert_eq!(m_name, "Retty-windows-x86_64-setup.exe");
                assert!(m_url.ends_with("Retty-windows-x86_64-setup.exe"));
                assert_eq!(m_sz, 14000000);
            }
            other => panic!("expected Available, got {other:?}"),
        }

        match parse_release_json(with_setup, "0.1.31", "windows", "aarch64").unwrap() {
            UpdateCheckOutcome::Available(u) => {
                assert_eq!(u.asset_name, "Retty-windows-arm64.zip");
                assert_eq!(
                    u.preferred_manual_asset().0,
                    "Retty-windows-arm64-setup.exe"
                );
            }
            other => panic!("expected Available, got {other:?}"),
        }

        // macOS falls back to the standard .tar.gz asset
        match parse_release_json(with_setup, "0.1.31", "macos", "aarch64").unwrap() {
            UpdateCheckOutcome::Available(u) => {
                assert_eq!(u.manual_asset_name, None);
                assert_eq!(u.preferred_manual_asset().0, "Retty-macos-arm64.tar.gz");
            }
            other => panic!("expected Available, got {other:?}"),
        }
    }

    #[test]
    fn builds_versioned_download_filenames_and_preserves_compound_extensions() {
        assert_eq!(
            versioned_download_filename("Retty-windows-x86_64-setup.exe", "v0.1.32"),
            "Retty-v0.1.32-windows-x86_64-setup.exe"
        );
        assert_eq!(
            versioned_download_filename("Retty-macos-arm64.tar.gz", "0.1.32"),
            "Retty-v0.1.32-macos-arm64.tar.gz"
        );
        assert_eq!(
            versioned_download_filename("Retty-v0.1.32-windows-x86_64.zip", "v0.1.32"),
            "Retty-v0.1.32-windows-x86_64.zip"
        );
        assert_eq!(
            versioned_download_filename("custom-pkg.exe", "v0.1.32"),
            "v0.1.32-custom-pkg.exe"
        );
        assert_eq!(
            split_filename_stem_and_ext("Retty-v0.1.32-macos-arm64.tar.gz"),
            ("Retty-v0.1.32-macos-arm64", ".tar.gz")
        );
        assert_eq!(
            split_filename_stem_and_ext("Retty-v0.1.32-windows-x86_64-setup.exe"),
            ("Retty-v0.1.32-windows-x86_64-setup", ".exe")
        );
    }

    #[test]
    fn extracts_tag_from_github_latest_redirect_location() {
        assert_eq!(
            extract_tag_from_redirect_location(
                "https://github.com/qiudaomao/Retty/releases/tag/v0.1.30"
            ),
            Some("v0.1.30".to_string())
        );
        assert_eq!(
            extract_tag_from_redirect_location(
                "https://github.com/qiudaomao/Retty/releases/tag/v0.2.0-beta.1?foo=bar"
            ),
            Some("v0.2.0-beta.1".to_string())
        );
        assert_eq!(
            extract_tag_from_redirect_location("https://github.com/qiudaomao/Retty/releases"),
            None
        );
    }
}
