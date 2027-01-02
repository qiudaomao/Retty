//! Local and remote image preview loader for Cmd/Ctrl+Click in terminal panes.
//! Supports:
//! - HTTP(S) image URLs (via `curl`, honoring optional update proxy / TLS setting)
//! - Local filesystem image paths (`~`, absolute, relative to pane `cwd`, `file://`)
//! - Remote `herdr-core` image files (via `HerdrClient::exec_command` — zero extra SSH)
//! - Remote SSH Rex image files (reusing Retty's SSH ControlMaster / askpass / jump config)

use crate::herdr::client::HerdrClient;
use anyhow::{anyhow, Context as _, Result};
#[cfg(feature = "gpui")]
use gpui::RenderImage;
#[cfg(feature = "gpui")]
use smallvec::SmallVec;
use std::path::PathBuf;
use std::process::Stdio;
#[cfg(feature = "gpui")]
use std::sync::Arc;
use tokio::process::Command;
use tokio::time::{timeout, Duration};

pub const MAX_PREVIEW_BYTES: usize = 25 * 1024 * 1024; // 25 MiB
#[cfg(feature = "gpui")]
const MAX_TEXTURE_DIM: u32 = 4096;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ImagePreviewSource {
    Url(String),
    FilePath {
        raw_path: String,
        cwd: Option<String>,
    },
}

impl ImagePreviewSource {
    /// Classify a raw target (HTTP/HTTPS URL vs local/remote filesystem path or `file://` URI).
    /// Also unwraps `file://` or CWD-prefixed HTTP(S) URLs (e.g. `file:///dir/https://host/img.png`).
    pub fn from_raw(raw_target: impl Into<String>, cwd: Option<String>) -> Self {
        let raw = raw_target.into();
        let trimmed = raw.trim();
        if let Some(url) = extract_http_url(trimmed) {
            Self::Url(url)
        } else {
            Self::FilePath {
                raw_path: trimmed.to_string(),
                cwd,
            }
        }
    }
}

#[cfg(feature = "gpui")]
#[derive(Clone)]
pub struct DecodedImagePreview {
    pub image: Arc<RenderImage>,
    pub width: u32,
    pub height: u32,
    pub byte_len: usize,
}

fn is_ellipsis_segment(seg: &str) -> bool {
    let decoded = percent_decode(seg);
    let s = decoded.trim();
    !s.is_empty()
        && ((s.chars().count() >= 3 && s.chars().all(|c| c == '.' || c == '…'))
            || s.chars().all(|c| c == '…'))
}

fn has_ellipsis_path_segment(path_or_url: &str) -> bool {
    let trimmed = path_or_url.trim();
    let no_frag = trimmed.split('#').next().unwrap_or(trimmed);
    let no_query = no_frag.split('?').next().unwrap_or(no_frag);
    no_query.split(['/', '\\']).any(is_ellipsis_segment)
}

/// Return true if `s` (a path or URL) ends with a supported raster image extension.
pub fn is_image_extension(s: &str) -> bool {
    let trimmed = s.trim();
    if has_ellipsis_path_segment(trimmed) {
        return false;
    }
    let without_frag = trimmed.split('#').next().unwrap_or(trimmed);
    let without_query = without_frag.split('?').next().unwrap_or(without_frag);
    let filename = without_query
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(without_query);
    let Some((stem, ext)) = filename.rsplit_once('.') else {
        return false;
    };
    if stem.is_empty() || stem.chars().all(|c| c == '.' || c == '…') {
        return false;
    }
    if ext.contains('/') || ext.contains('\\') || ext.len() > 5 {
        return false;
    }
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp" | "ico" | "tif" | "tiff"
    )
}

pub fn is_http_url(s: &str) -> bool {
    let trimmed = s.trim();
    let low = trimmed.to_ascii_lowercase();
    if !(low.starts_with("https://") || low.starts_with("http://")) {
        return false;
    }
    let Ok(parsed) = url::Url::parse(trimmed) else {
        return false;
    };
    let host_ok = match parsed.host() {
        Some(url::Host::Domain(domain)) => {
            !domain.is_empty()
                && !domain.starts_with('.')
                && !domain.ends_with('.')
                && !domain.contains("..")
                && !domain.contains('…')
                && domain
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.')
        }
        Some(url::Host::Ipv4(_)) | Some(url::Host::Ipv6(_)) => true,
        None => false,
    };
    if !host_ok {
        return false;
    }
    if parsed
        .path_segments()
        .is_some_and(|mut segs| segs.any(is_ellipsis_segment))
    {
        return false;
    }
    true
}

/// Extract a valid `http://` or `https://` URL from a raw link/path target.
/// Recognizes direct HTTP(S) URLs as well as `file://<cwd>/https://...` or `/<cwd>/https://...`
/// emitted by some CLIs/TUIs that accidentally join a URL onto their working directory.
pub fn extract_http_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if is_http_url(trimmed) {
        return Some(trimmed.to_string());
    }
    let decoded = decode_file_url_to_path(trimmed);
    let candidate = decoded.as_deref().unwrap_or(trimmed);
    let lower = candidate.to_ascii_lowercase();
    for needle in ["/https://", "/http://", "\\https://", "\\http://"] {
        if let Some(idx) = lower.find(needle) {
            let url_part = &candidate[idx + 1..];
            if is_http_url(url_part) {
                return Some(url_part.to_string());
            }
        }
    }
    None
}

pub fn is_image_url(url: &str) -> bool {
    is_http_url(url) && is_image_extension(url)
}

/// Decode a `file://` URI into a local/remote filesystem path.
pub fn decode_file_url_to_path(uri: &str) -> Option<String> {
    let rest = uri.strip_prefix("file://")?;
    let path_part = if let Some(after_local) = rest.strip_prefix("localhost/") {
        format!("/{after_local}")
    } else if rest.starts_with('/') {
        rest.to_string()
    } else {
        // file://hostname/path -> /path
        let (_, p) = rest.split_once('/')?;
        format!("/{p}")
    };
    let decoded = percent_decode(&path_part);
    // Windows file URL: `/C:/Users/...` -> `C:/Users/...`
    let bytes = decoded.as_bytes();
    if bytes.len() >= 3 && bytes[0] == b'/' && bytes[1].is_ascii_alphabetic() && bytes[2] == b':' {
        Some(decoded[1..].to_string())
    } else {
        Some(decoded)
    }
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(h), Some(l)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push((h << 4) | l);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

pub fn looks_like_windows_path(p: &str) -> bool {
    let b = p.as_bytes();
    (b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':') || p.starts_with(r"\\")
}

/// Resolve a clicked terminal path (absolute, `~/...`, `file://...`, or relative) against `cwd`.
pub fn resolve_path_against_cwd(raw_path: &str, cwd: Option<&str>) -> String {
    let trimmed = raw_path.trim();
    if let Some(url) = extract_http_url(trimmed) {
        return url;
    }
    let base = if let Some(decoded) = decode_file_url_to_path(trimmed) {
        decoded
    } else {
        trimmed.to_string()
    };
    if base.starts_with('/')
        || base.starts_with("~/")
        || base.starts_with("~\\")
        || base == "~"
        || looks_like_windows_path(&base)
        || is_http_url(&base)
    {
        return base;
    }
    let Some(dir) = cwd.map(str::trim).filter(|s| !s.is_empty()) else {
        return base;
    };
    let clean_rel = base
        .strip_prefix("./")
        .or_else(|| base.strip_prefix(r".\"))
        .unwrap_or(&base);
    if looks_like_windows_path(dir) {
        let sep = if dir.ends_with('\\') || dir.ends_with('/') {
            ""
        } else {
            "\\"
        };
        format!("{dir}{sep}{}", clean_rel.replace('/', "\\"))
    } else {
        let sep = if dir.ends_with('/') { "" } else { "/" };
        format!("{dir}{sep}{clean_rel}")
    }
}

pub fn display_filename(path_or_url: &str) -> String {
    let no_frag = path_or_url.split('#').next().unwrap_or(path_or_url);
    let no_query = no_frag.split('?').next().unwrap_or(no_frag);
    no_query
        .rsplit(['/', '\\'])
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or(no_query)
        .to_string()
}

pub fn format_byte_size(bytes: usize) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.2} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

/// Decode raw image bytes into a GPU-ready BGRA8 `RenderImage` (downscaling if larger than 4096px).
#[cfg(feature = "gpui")]
pub fn decode_image_bytes(bytes: &[u8]) -> Result<DecodedImagePreview> {
    if bytes.is_empty() {
        return Err(anyhow!("Image file is empty"));
    }
    if bytes.len() > MAX_PREVIEW_BYTES {
        return Err(anyhow!(
            "Image exceeds {} MB preview limit",
            MAX_PREVIEW_BYTES / (1024 * 1024)
        ));
    }
    let dyn_img = image::load_from_memory(bytes).context("Unsupported or corrupted image format")?;
    let orig_w = dyn_img.width();
    let orig_h = dyn_img.height();
    let resized = if orig_w > MAX_TEXTURE_DIM || orig_h > MAX_TEXTURE_DIM {
        dyn_img.resize(
            MAX_TEXTURE_DIM,
            MAX_TEXTURE_DIM,
            image::imageops::FilterType::Triangle,
        )
    } else {
        dyn_img
    };
    let rgba = resized.to_rgba8();
    let (w, h) = rgba.dimensions();
    let mut bgra = rgba.into_raw();
    for px in bgra.chunks_exact_mut(4) {
        px.swap(0, 2);
    }
    let buf = image::RgbaImage::from_raw(w, h, bgra)
        .ok_or_else(|| anyhow!("Failed to construct image buffer"))?;
    let frame = image::Frame::new(buf);
    let render_image = Arc::new(RenderImage::new(SmallVec::from_elem(frame, 1)));
    Ok(DecodedImagePreview {
        image: render_image,
        width: orig_w,
        height: orig_h,
        byte_len: bytes.len(),
    })
}

/// Parse curl stderr / exit code into an actionable preview error message.
fn format_curl_image_error(stderr: &str, exit_code: Option<i32>) -> String {
    let trimmed = stderr.trim();
    let lower = trimmed.to_ascii_lowercase();
    if exit_code == Some(63) || lower.contains("maximum file size exceeded") {
        return "Image exceeds 25 MB preview limit".to_string();
    }
    if exit_code == Some(28)
        || lower.contains("operation timed out")
        || lower.contains("timed out")
    {
        return "Timed out downloading image".to_string();
    }
    if exit_code == Some(60)
        || lower.contains("ssl certificate")
        || lower.contains("certificate problem")
    {
        return "TLS certificate verification failed (try enabling Ignore TLS errors in Settings)"
            .to_string();
    }
    if let Some(pos) = lower.find("the requested url returned error:") {
        let after = trimmed[pos + "the requested url returned error:".len()..].trim();
        let code: String = after.chars().take_while(|c| c.is_ascii_digit()).collect();
        return match code.as_str() {
            "404" => "HTTP 404 (image not found)".to_string(),
            "403" => "HTTP 403 (access forbidden)".to_string(),
            "401" => "HTTP 401 (authentication required)".to_string(),
            c if !c.is_empty() => format!("HTTP {c}"),
            _ => trimmed.to_string(),
        };
    }
    if let Some(pos) = lower.find("could not resolve host:") {
        let host = trimmed[pos + "could not resolve host:".len()..].trim();
        if !host.is_empty() {
            return format!("Could not resolve host: {host}");
        }
    } else if exit_code == Some(6) && trimmed.is_empty() {
        return "Could not resolve host".to_string();
    }
    if trimmed.is_empty() {
        "Failed to download image URL".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Download an HTTP(S) image URL using system `curl`.
pub async fn fetch_image_url(
    url: &str,
    proxy: Option<&str>,
    ignore_tls: bool,
) -> Result<Vec<u8>> {
    let curl = if cfg!(target_os = "windows") {
        "curl.exe"
    } else {
        "curl"
    };
    let mut cmd = Command::new(curl);
    cmd.args([
        "-fsSL",
        "--max-time",
        "15",
        "--max-filesize",
        &MAX_PREVIEW_BYTES.to_string(),
    ]);
    if let Some(p) = proxy.map(str::trim).filter(|s| !s.is_empty()) {
        cmd.args(["--proxy", p]);
    }
    if ignore_tls {
        cmd.arg("-k");
    }
    cmd.arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(target_os = "windows")]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let out = timeout(Duration::from_secs(18), cmd.output())
        .await
        .map_err(|_| anyhow!("Timed out downloading image"))??;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(anyhow!("{}", format_curl_image_error(&err, out.status.code())));
    }
    if out.stdout.len() > MAX_PREVIEW_BYTES {
        return Err(anyhow!(
            "Image exceeds 25 MB preview limit ({})",
            format_byte_size(out.stdout.len())
        ));
    }
    Ok(out.stdout)
}

/// Read an image from the local machine (expanding leading `~`).
pub async fn fetch_local_image(resolved_path: &str) -> Result<Vec<u8>> {
    let expanded: PathBuf = if let Some(rest) = resolved_path
        .strip_prefix("~/")
        .or_else(|| resolved_path.strip_prefix(r"~\"))
    {
        dirs::home_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join(rest)
    } else {
        PathBuf::from(resolved_path)
    };
    tokio::task::spawn_blocking(move || {
        let meta = match std::fs::metadata(&expanded) {
            Ok(m) => m,
            Err(e) => {
                return Err(match e.kind() {
                    std::io::ErrorKind::NotFound => anyhow!(
                        "Local file not found (it may have been deleted or belongs to another host)"
                    ),
                    std::io::ErrorKind::PermissionDenied => {
                        anyhow!("Permission denied when reading local file")
                    }
                    _ => anyhow!("Cannot access local file: {e}"),
                });
            }
        };
        if !meta.is_file() {
            return Err(if meta.is_dir() {
                anyhow!("Path is a directory, not an image file")
            } else {
                anyhow!("Path is not a regular file")
            });
        }
        if meta.len() as usize > MAX_PREVIEW_BYTES {
            return Err(anyhow!(
                "Image exceeds 25 MB preview limit ({})",
                format_byte_size(meta.len() as usize)
            ));
        }
        std::fs::read(&expanded).map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => anyhow!(
                "Local file not found (it may have been deleted or belongs to another host)"
            ),
            std::io::ErrorKind::PermissionDenied => {
                anyhow!("Permission denied when reading local file")
            }
            _ => anyhow!("Failed to read local file: {e}"),
        })
    })
    .await
    .map_err(|e| anyhow!("Read task failed: {e}"))?
}

fn map_remote_read_exit_code(code: i32) -> Option<anyhow::Error> {
    match code {
        2 => Some(anyhow!(
            "Remote file not found (it may have been deleted or moved)"
        )),
        3 => Some(anyhow!("Remote image exceeds 25 MB preview limit")),
        4 => Some(anyhow!("Permission denied on remote host")),
        5 => Some(anyhow!("Remote path is a directory or not a regular file")),
        _ => None,
    }
}

#[cfg(feature = "mobile-ssh")]
fn map_remote_read_exit_code_u32(code: u32) -> Option<anyhow::Error> {
    i32::try_from(code).ok().and_then(map_remote_read_exit_code)
}

/// Normalize raw Rex WebSocket filesystem error strings into canonical remote image errors.
pub fn normalize_remote_fs_error(err: anyhow::Error) -> anyhow::Error {
    let raw = err.to_string();
    let lower = raw.to_ascii_lowercase();
    if lower.contains("no such file")
        || lower.contains("enoent")
        || lower.contains("not found")
        || lower.contains("cannot find the file")
        || lower.contains("does not exist")
    {
        return anyhow!("Remote file not found (it may have been deleted or moved)");
    }
    if lower.contains("permission denied")
        || lower.contains("eacces")
        || lower.contains("access is denied")
        || lower.contains("operation not permitted")
    {
        return anyhow!("Permission denied on remote host");
    }
    if lower.contains("is a directory")
        || lower.contains("eisdir")
        || lower.contains("not a file")
    {
        return anyhow!("Remote path is a directory or not a regular file");
    }
    err
}

/// Return true if `err` represents a terminal condition (file missing, permission denied, invalid
/// file type, or >25 MB) where falling back to an alternate remote transport cannot succeed.
pub fn is_terminal_image_error(err: &anyhow::Error) -> bool {
    let msg = err.to_string();
    msg.contains("file not found")
        || msg.contains("Permission denied")
        || msg.contains("not a regular file")
        || msg.contains("is a directory")
        || msg.contains("exceeds 25 MB")
}

/// Format a raw image preview error into a clear, localized message for display in the modal.
pub fn format_image_preview_error(raw: &str, lang: crate::i18n::Lang) -> String {
    let trimmed = raw.trim();
    if trimmed.contains("Local file not found") {
        return lang
            .pick(
                "File not found on this machine (it may have been deleted or created on another host)",
                "本机未找到该文件（可能已被删除，或该文件位于其他主机）",
            )
            .to_string();
    }
    if trimmed.contains("Remote file not found") {
        return lang
            .pick(
                "File not found on remote host (it may have been deleted or moved)",
                "远端主机未找到该文件（可能已被删除或移动）",
            )
            .to_string();
    }
    if trimmed.contains("Permission denied when reading local file") {
        return lang
            .pick(
                "Permission denied when reading this file",
                "没有读取该文件的权限",
            )
            .to_string();
    }
    if trimmed.contains("Permission denied on remote host") {
        return lang
            .pick(
                "Permission denied on remote host",
                "远端主机没有读取该文件的权限",
            )
            .to_string();
    }
    if trimmed.contains("Path is a directory")
        || trimmed.contains("not a regular file")
    {
        return lang
            .pick(
                "Path is a directory or not a regular image file",
                "该路径是目录或不是普通图片文件",
            )
            .to_string();
    }
    if trimmed.contains("exceeds 25 MB preview limit") {
        let size_suffix = trimmed
            .rsplit_once('(')
            .and_then(|(_, rest)| rest.strip_suffix(')'))
            .map(|sz| format!(" ({sz})"))
            .unwrap_or_default();
        return format!(
            "{}{}",
            lang.pick("Image exceeds 25 MB preview limit", "图片超过 25 MB 预览大小限制"),
            size_suffix
        );
    }
    if trimmed.contains("Image file is empty") {
        return lang
            .pick("Image file is empty (0 bytes)", "图片文件为空（0 字节）")
            .to_string();
    }
    if trimmed.contains("Unsupported or corrupted image") {
        return lang
            .pick(
                "Unsupported or corrupted image format",
                "不支持的图片格式或文件已损坏",
            )
            .to_string();
    }
    if trimmed.contains("Host not found") || trimmed.contains("host is offline") {
        return lang
            .pick("Host is offline or unavailable", "主机已离线或不可用")
            .to_string();
    }
    if trimmed.contains("Timed out") || trimmed.contains("timed out") {
        return lang
            .pick("Timed out while loading image", "加载图片超时")
            .to_string();
    }
    if trimmed.contains("HTTP 404") {
        return lang
            .pick(
                "Image URL not found (HTTP 404)",
                "图片链接不存在（HTTP 404）",
            )
            .to_string();
    }
    if trimmed.contains("HTTP 403") {
        return lang
            .pick(
                "Access forbidden for image URL (HTTP 403)",
                "无权访问该图片链接（HTTP 403）",
            )
            .to_string();
    }
    if trimmed.contains("HTTP 401") {
        return lang
            .pick(
                "Authentication required for image URL (HTTP 401)",
                "该图片链接需要登录认证（HTTP 401）",
            )
            .to_string();
    }
    if let Some((_, host)) = trimmed.split_once("Could not resolve host:") {
        let host = host.trim();
        if !host.is_empty() {
            return match lang {
                crate::i18n::Lang::En => format!("Could not resolve host: {host}"),
                crate::i18n::Lang::Zh => format!("无法解析图片域名：{host}"),
            };
        }
    }
    if trimmed.contains("TLS certificate verification failed") {
        return lang
            .pick(
                "TLS certificate verification failed (try enabling Ignore TLS errors in Settings)",
                "TLS 证书校验失败（可在设置中尝试开启“忽略 TLS 证书错误”）",
            )
            .to_string();
    }
    trimmed.to_string()
}

fn decode_base64_output(raw: &[u8]) -> Result<Vec<u8>> {
    use base64::Engine as _;
    let cleaned: Vec<u8> = raw
        .iter()
        .copied()
        .filter(|b| !b.is_ascii_whitespace())
        .collect();
    if cleaned.is_empty() {
        return Err(anyhow!("Remote file returned empty data"));
    }
    base64::engine::general_purpose::STANDARD
        .decode(&cleaned)
        .context("Failed to decode remote base64 image payload")
}

fn windows_read_b64_ps_script(path: &str) -> String {
    let esc = path.replace('\'', "''");
    format!(
        "$p = '{esc}'; \
         if ($p.StartsWith('~/') -or $p.StartsWith('~\\')) {{ $p = Join-Path $HOME $p.Substring(2) }}; \
         if (!(Test-Path -LiteralPath $p)) {{ exit 2 }}; \
         if (!(Test-Path -LiteralPath $p -PathType Leaf)) {{ exit 5 }}; \
         try {{ \
           $len = (Get-Item -LiteralPath $p -ErrorAction Stop).Length; \
           if ($len -gt {MAX_PREVIEW_BYTES}) {{ exit 3 }}; \
           [Convert]::ToBase64String([IO.File]::ReadAllBytes($p)) \
         }} catch {{ \
           if ($_.Exception -is [System.UnauthorizedAccessException] -or $_.Exception.InnerException -is [System.UnauthorizedAccessException]) {{ exit 4 }}; \
           throw \
         }}"
    )
}

fn encode_ps_utf16le_base64(script: &str) -> String {
    use base64::Engine as _;
    let mut bytes = Vec::with_capacity(script.len() * 2);
    for unit in script.encode_utf16() {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

fn single_quote_posix(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\"'\"'"))
}

/// Read an image file from a remote `herdr-core` host via `machine.exec`.
pub async fn fetch_remote_image_via_herdr(
    client: &HerdrClient,
    resolved_path: &str,
) -> Result<Vec<u8>> {
    if looks_like_windows_path(resolved_path) {
        let script = windows_read_b64_ps_script(resolved_path);
        let (code, out) = client
            .exec_command(
                &[
                    "powershell.exe",
                    "-NoProfile",
                    "-NonInteractive",
                    "-Command",
                    &script,
                ],
                15,
            )
            .await?;
        return match code {
            0 => decode_base64_output(&out),
            c => match map_remote_read_exit_code(c) {
                Some(err) => Err(err),
                None => Err(anyhow!("Failed to read remote Windows file (exit {c})")),
            },
        };
    }

    let unix_script = format!(
        "p=\"$1\"; case \"$p\" in \"~/\"*) p=\"$HOME/${{p#\\~/}}\" ;; esac; \
         [ -e \"$p\" ] || exit 2; \
         [ -f \"$p\" ] || exit 5; \
         [ -r \"$p\" ] || exit 4; \
         sz=$(wc -c < \"$p\" 2>/dev/null) || exit 4; \
         sz=$(printf '%s' \"$sz\" | tr -d ' \\t\\r\\n'); \
         [ -n \"$sz\" ] || exit 4; \
         [ \"$sz\" -le {MAX_PREVIEW_BYTES} ] || exit 3; \
         base64 < \"$p\""
    );
    let (code, out) = client
        .exec_command(&["sh", "-c", &unix_script, "_", resolved_path], 15)
        .await?;
    match code {
        0 => decode_base64_output(&out),
        c if map_remote_read_exit_code(c).is_some() => Err(map_remote_read_exit_code(c).unwrap()),
        _ => {
            // Fallback in case the herdr-core host is Windows with a relative path
            let script = windows_read_b64_ps_script(resolved_path);
            let (wcode, wout) = client
                .exec_command(
                    &[
                        "powershell.exe",
                        "-NoProfile",
                        "-NonInteractive",
                        "-Command",
                        &script,
                    ],
                    15,
                )
                .await?;
            match wcode {
                0 => decode_base64_output(&wout),
                c => match map_remote_read_exit_code(c) {
                    Some(err) => Err(err),
                    None => Err(anyhow!("Failed to read remote file (exit {code})")),
                },
            }
        }
    }
}

/// Read an image file from a remote SSH Rex host (reusing SSH mux & askpass/jump config).
#[cfg(feature = "mobile-ssh")]
pub async fn fetch_remote_image_via_ssh(
    ssh_target_raw: &str,
    resolved_path: &str,
) -> Result<Vec<u8>> {
    let max_b64_bytes = (MAX_PREVIEW_BYTES * 4) / 3 + 1024 * 1024;
    if looks_like_windows_path(resolved_path) {
        let encoded = encode_ps_utf16le_base64(&windows_read_b64_ps_script(resolved_path));
        let cmd = format!("powershell.exe -NoProfile -NonInteractive -EncodedCommand {encoded}");
        let (code, stdout, stderr) = timeout(
            Duration::from_secs(20),
            crate::ssh_russh::exec_output_with_status(ssh_target_raw, &cmd, max_b64_bytes),
        )
        .await
        .map_err(|_| anyhow!("Timed out reading remote image over SSH"))??;
        return match code {
            Some(0) | None if !stdout.is_empty() => decode_base64_output(&stdout),
            other => {
                if let Some(err) = other.and_then(map_remote_read_exit_code_u32) {
                    return Err(err);
                }
                let err_txt = String::from_utf8_lossy(&stderr).trim().to_string();
                Err(anyhow!(
                    "{}",
                    if err_txt.is_empty() {
                        format!("SSH image read failed (exit {code:?})")
                    } else {
                        err_txt
                    }
                ))
            }
        };
    }

    let posix_script = format!(
        "p=\"$1\"; case \"$p\" in \"~/\"*) p=\"$HOME/${{p#\\~/}}\" ;; esac; \
         [ -e \"$p\" ] || exit 2; \
         [ -f \"$p\" ] || exit 5; \
         [ -r \"$p\" ] || exit 4; \
         sz=$(wc -c < \"$p\" 2>/dev/null) || exit 4; \
         sz=$(printf '%s' \"$sz\" | tr -d ' \\t\\r\\n'); \
         [ -n \"$sz\" ] || exit 4; \
         [ \"$sz\" -le {MAX_PREVIEW_BYTES} ] || exit 3; \
         cat -- \"$p\""
    );
    let unix_cmd = format!(
        "sh -c {} _ {}",
        single_quote_posix(&posix_script),
        single_quote_posix(resolved_path)
    );
    let (code, stdout, stderr) = timeout(
        Duration::from_secs(20),
        crate::ssh_russh::exec_output_with_status(ssh_target_raw, &unix_cmd, MAX_PREVIEW_BYTES),
    )
    .await
    .map_err(|_| anyhow!("Timed out reading remote image over SSH"))??;
    match code {
        Some(0) => {
            if stdout.len() > MAX_PREVIEW_BYTES {
                return Err(anyhow!(
                    "Remote image exceeds 25 MB preview limit ({})",
                    format_byte_size(stdout.len())
                ));
            }
            Ok(stdout)
        }
        other => {
            if let Some(err) = other.and_then(map_remote_read_exit_code_u32) {
                return Err(err);
            }
            // Fallback for Windows OpenSSH target with a relative path
            let encoded = encode_ps_utf16le_base64(&windows_read_b64_ps_script(resolved_path));
            let wcmd =
                format!("powershell.exe -NoProfile -NonInteractive -EncodedCommand {encoded}");
            if let Ok(Ok((Some(wcode), wout, _))) = timeout(
                Duration::from_secs(20),
                crate::ssh_russh::exec_output_with_status(ssh_target_raw, &wcmd, max_b64_bytes),
            )
            .await
            {
                if wcode == 0 {
                    return decode_base64_output(&wout);
                }
                if let Some(err) = map_remote_read_exit_code_u32(wcode) {
                    return Err(err);
                }
            }
            let err_txt = String::from_utf8_lossy(&stderr).trim().to_string();
            Err(anyhow!(
                "{}",
                if err_txt.is_empty() {
                    format!("SSH image read failed (exit {code:?})")
                } else {
                    err_txt
                }
            ))
        }
    }
}

#[cfg(not(feature = "mobile-ssh"))]
fn build_ssh_image_command(ssh_target_raw: &str, remote_cmd: &str) -> Command {
    let (ssh_target, jump_host) = crate::config::split_ssh_authority_and_jump(ssh_target_raw);
    let ssh_url = if ssh_target.to_ascii_lowercase().starts_with("ssh://") {
        ssh_target.to_string()
    } else {
        format!("ssh://{ssh_target}")
    };

    let mut cmd = Command::new("ssh");
    cmd.arg("-T")
        .arg("-o")
        .arg("ConnectTimeout=6")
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
    cmd.arg("--").arg(&ssh_url).arg(remote_cmd);
    cmd
}

/// Read an image file from a remote SSH Rex host (reusing SSH mux & askpass/jump config).
#[cfg(not(feature = "mobile-ssh"))]
pub async fn fetch_remote_image_via_ssh(
    ssh_target_raw: &str,
    resolved_path: &str,
) -> Result<Vec<u8>> {
    if looks_like_windows_path(resolved_path) {
        let encoded = encode_ps_utf16le_base64(&windows_read_b64_ps_script(resolved_path));
        let remote_cmd =
            format!("powershell.exe -NoProfile -NonInteractive -EncodedCommand {encoded}");
        let cmd = build_ssh_image_command(ssh_target_raw, &remote_cmd);
        let out = crate::ssh::run_ssh_command_output(
            cmd,
            Duration::from_secs(18),
            "Timed out reading remote image over SSH",
        )
        .await?;
        return match out.status.code() {
            Some(0) => decode_base64_output(&out.stdout),
            Some(c) if map_remote_read_exit_code(c).is_some() => {
                Err(map_remote_read_exit_code(c).unwrap())
            }
            code => {
                let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
                Err(anyhow!(
                    "{}",
                    if stderr.is_empty() {
                        format!("SSH image read failed (exit {code:?})")
                    } else {
                        stderr
                    }
                ))
            }
        };
    }

    let posix_script = format!(
        "p=\"$1\"; case \"$p\" in \"~/\"*) p=\"$HOME/${{p#\\~/}}\" ;; esac; \
         [ -e \"$p\" ] || exit 2; \
         [ -f \"$p\" ] || exit 5; \
         [ -r \"$p\" ] || exit 4; \
         sz=$(wc -c < \"$p\" 2>/dev/null) || exit 4; \
         sz=$(printf '%s' \"$sz\" | tr -d ' \\t\\r\\n'); \
         [ -n \"$sz\" ] || exit 4; \
         [ \"$sz\" -le {MAX_PREVIEW_BYTES} ] || exit 3; \
         cat -- \"$p\""
    );
    let unix_cmd = format!(
        "sh -c {} _ {}",
        single_quote_posix(&posix_script),
        single_quote_posix(resolved_path)
    );
    let cmd = build_ssh_image_command(ssh_target_raw, &unix_cmd);
    let out = crate::ssh::run_ssh_command_output(
        cmd,
        Duration::from_secs(18),
        "Timed out reading remote image over SSH",
    )
    .await?;
    match out.status.code() {
        Some(0) => {
            if out.stdout.len() > MAX_PREVIEW_BYTES {
                return Err(anyhow!(
                    "Remote image exceeds 25 MB preview limit ({})",
                    format_byte_size(out.stdout.len())
                ));
            }
            Ok(out.stdout)
        }
        Some(c) if map_remote_read_exit_code(c).is_some() => {
            Err(map_remote_read_exit_code(c).unwrap())
        }
        code => {
            // Fallback for Windows OpenSSH target with a relative path
            let encoded = encode_ps_utf16le_base64(&windows_read_b64_ps_script(resolved_path));
            let wremote_cmd =
                format!("powershell.exe -NoProfile -NonInteractive -EncodedCommand {encoded}");
            let wcmd = build_ssh_image_command(ssh_target_raw, &wremote_cmd);
            if let Ok(wout) = crate::ssh::run_ssh_command_output(
                wcmd,
                Duration::from_secs(18),
                "Timed out reading remote image over SSH",
            )
            .await
            {
                if wout.status.success() {
                    return decode_base64_output(&wout.stdout);
                }
                if let Some(err) = wout.status.code().and_then(map_remote_read_exit_code) {
                    return Err(err);
                }
            }
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
            Err(anyhow!(
                "{}",
                if stderr.is_empty() {
                    format!("SSH image read failed (exit {code:?})")
                } else {
                    stderr
                }
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_image_extensions_and_urls() {
        assert!(is_image_extension("/tmp/shot.png"));
        assert!(is_image_extension("C:\\Users\\a\\pic.JPEG"));
        assert!(is_image_extension("https://cdn.example.com/img.webp?w=800#top"));
        assert!(!is_image_extension("/tmp/main.rs"));
        assert!(!is_image_extension("https://example.com/docs"));
        assert!(is_image_url("https://example.com/a/b.png?v=1"));
        assert!(!is_image_url("file:///tmp/a.png"));
    }

    #[test]
    fn resolves_paths_against_unix_and_windows_cwds() {
        assert_eq!(
            resolve_path_against_cwd("./shots/ui.png", Some("/home/dev/proj")),
            "/home/dev/proj/shots/ui.png"
        );
        assert_eq!(
            resolve_path_against_cwd("/tmp/abs.jpg", Some("/home/dev/proj")),
            "/tmp/abs.jpg"
        );
        assert_eq!(
            resolve_path_against_cwd("~/Desktop/cap.png", Some("/home/dev/proj")),
            "~/Desktop/cap.png"
        );
        assert_eq!(
            resolve_path_against_cwd("assets/icon.png", Some(r"D:\dev\Retty")),
            r"D:\dev\Retty\assets\icon.png"
        );
        assert_eq!(
            resolve_path_against_cwd("file:///Users/zfu/My%20Shot.png", None),
            "/Users/zfu/My Shot.png"
        );
        assert_eq!(
            resolve_path_against_cwd("file:///C:/Users/zfu/cap.png", None),
            "C:/Users/zfu/cap.png"
        );
    }

    #[test]
    fn classifies_http_urls_and_never_joins_cwd() {
        let gh = "https://github.com/qiudaomao/iDroid/releases/download/pr-assets/pr6376-mac-hardware-after.png";
        assert!(is_http_url(gh));
        assert!(is_http_url("  HTTP://example.com/a.png "));
        assert!(!is_http_url("file:///tmp/a.png"));
        assert!(!is_http_url("./shots/ui.png"));
        assert!(!is_http_url("https://...png"));
        assert!(!is_http_url("https://.../foo.png"));
        assert!(!is_http_url("https://…/a.png"));
        assert!(!is_http_url("https://github.com/.../a.png"));
        assert!(!is_http_url("https://github.com/…/a.png"));
        assert!(is_http_url("https://github.com/org/repo/compare/v1.0...v2.0"));
        assert!(extract_http_url("file:///Users/zfu/proj/https://github.com/.../a.png").is_none());
        assert!(!is_image_url("https://...png"));
        assert!(!is_image_url("https://github.com/.../a.png"));
        assert!(!is_image_extension("https://github.com/.../a.png"));
        assert!(!is_image_extension("/Users/zfu/.../shot.png"));
        assert!(is_image_extension("../shots/ui.png"));
        assert!(is_image_extension("./shots/ui.png"));
        assert!(!is_image_extension("...png"));
        assert!(!is_image_extension(".png"));
        assert!(is_image_extension("/dir/.hidden.png"));
        assert!(is_image_extension("/dir/shot.png"));

        assert_eq!(
            resolve_path_against_cwd(gh, Some("/Users/zfu/proj/ios_proj/iDroid")),
            gh
        );
        assert_eq!(
            ImagePreviewSource::from_raw(format!("  {gh}  "), Some("/Users/zfu/proj/ios_proj/iDroid".into())),
            ImagePreviewSource::Url(gh.to_string())
        );

        let wrapped_file = format!("file:///Users/zfu/proj/ios_proj/iDroid/{gh}");
        let wrapped_dir = format!("/Users/zfu/proj/ios_proj/iDroid/{gh}");
        assert_eq!(extract_http_url(&wrapped_file).as_deref(), Some(gh));
        assert_eq!(extract_http_url(&wrapped_dir).as_deref(), Some(gh));
        assert_eq!(
            resolve_path_against_cwd(&wrapped_file, Some("/Users/zfu/proj/ios_proj/iDroid")),
            gh
        );
        assert_eq!(
            ImagePreviewSource::from_raw(&wrapped_file, Some("/Users/zfu/proj/ios_proj/iDroid".into())),
            ImagePreviewSource::Url(gh.to_string())
        );
        assert_eq!(
            ImagePreviewSource::from_raw(&wrapped_dir, Some("/Users/zfu/proj/ios_proj/iDroid".into())),
            ImagePreviewSource::Url(gh.to_string())
        );

        let proxy = "https://proxy.example.com/get/https://cdn.example.com/a.png";
        assert_eq!(extract_http_url(proxy).as_deref(), Some(proxy));

        assert_eq!(
            ImagePreviewSource::from_raw("file:///tmp/a.png", Some("/home/dev".into())),
            ImagePreviewSource::FilePath {
                raw_path: "file:///tmp/a.png".to_string(),
                cwd: Some("/home/dev".into()),
            }
        );
        assert_eq!(
            ImagePreviewSource::from_raw("./shots/ui.png", Some("/home/dev".into())),
            ImagePreviewSource::FilePath {
                raw_path: "./shots/ui.png".to_string(),
                cwd: Some("/home/dev".into()),
            }
        );
    }

    #[cfg(not(feature = "mobile-ssh"))]
    #[test]
    fn ssh_image_command_uses_ssh_uri_scheme_and_jump() {
        let cmd = build_ssh_image_command(
            "zfu@192.168.1.5:2222?jump=bastion:2200",
            "cat /tmp/a.png",
        );
        let args: Vec<String> = cmd
            .as_std()
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        let jump_pos = args.iter().position(|a| a == "-J").expect("-J arg present");
        assert_eq!(args.get(jump_pos + 1).map(String::as_str), Some("bastion:2200"));
        let sep_pos = args.iter().position(|a| a == "--").expect("-- separator present");
        assert_eq!(
            args.get(sep_pos + 1).map(String::as_str),
            Some("ssh://zfu@192.168.1.5:2222")
        );
        assert_eq!(
            args.get(sep_pos + 2).map(String::as_str),
            Some("cat /tmp/a.png")
        );
        assert!(!args.iter().any(|a| a == "zfu@192.168.1.5:2222"));
    }

    #[cfg(feature = "gpui")]
    #[test]
    fn decodes_png_bytes_to_render_image() {
        let img = image::RgbaImage::from_pixel(2, 3, image::Rgba([255, 0, 128, 255]));
        let mut buf = Vec::new();
        img.write_to(&mut std::io::Cursor::new(&mut buf), image::ImageFormat::Png)
            .expect("encode png");
        let decoded = decode_image_bytes(&buf).expect("decode preview");
        assert_eq!((decoded.width, decoded.height), (2, 3));
        assert_eq!(decoded.byte_len, buf.len());
    }

    #[tokio::test]
    async fn fetch_local_image_reports_missing_and_directory_clearly() {
        let missing = std::env::temp_dir().join("retty_nonexistent_preview_test_12345.png");
        let _ = std::fs::remove_file(&missing);
        let err = fetch_local_image(&missing.to_string_lossy())
            .await
            .expect_err("missing file should fail");
        assert!(
            err.to_string().contains("Local file not found"),
            "unexpected missing error: {err}"
        );

        let dir = std::env::temp_dir();
        let dir_err = fetch_local_image(&dir.to_string_lossy())
            .await
            .expect_err("directory should fail");
        assert!(
            dir_err.to_string().contains("Path is a directory"),
            "unexpected dir error: {dir_err}"
        );
    }

    #[test]
    fn maps_remote_exit_codes_and_curl_and_rex_errors() {
        assert!(map_remote_read_exit_code(2)
            .unwrap()
            .to_string()
            .contains("Remote file not found"));
        assert!(map_remote_read_exit_code(3)
            .unwrap()
            .to_string()
            .contains("exceeds 25 MB preview limit"));
        assert!(map_remote_read_exit_code(4)
            .unwrap()
            .to_string()
            .contains("Permission denied on remote host"));
        assert!(map_remote_read_exit_code(5)
            .unwrap()
            .to_string()
            .contains("not a regular file"));
        assert!(map_remote_read_exit_code(1).is_none());

        assert_eq!(
            format_curl_image_error("curl: (22) The requested URL returned error: 404", Some(22)),
            "HTTP 404 (image not found)"
        );
        assert_eq!(
            format_curl_image_error("curl: (22) The requested URL returned error: 403 Forbidden", Some(22)),
            "HTTP 403 (access forbidden)"
        );
        assert_eq!(
            format_curl_image_error("curl: (22) The requested URL returned error: 401", Some(22)),
            "HTTP 401 (authentication required)"
        );
        assert_eq!(
            format_curl_image_error("curl: (63) Maximum file size exceeded", Some(63)),
            "Image exceeds 25 MB preview limit"
        );
        assert_eq!(
            format_curl_image_error("curl: (28) Operation timed out after 15000 ms", Some(28)),
            "Timed out downloading image"
        );
        assert_eq!(
            format_curl_image_error("curl: (6) Could not resolve host: cdn.example.com", Some(6)),
            "Could not resolve host: cdn.example.com"
        );
        assert!(
            format_curl_image_error("curl: (60) SSL certificate problem: self signed", Some(60))
                .contains("TLS certificate verification failed")
        );

        assert!(normalize_remote_fs_error(anyhow!("ENOENT: no such file"))
            .to_string()
            .contains("Remote file not found"));
        assert!(normalize_remote_fs_error(anyhow!("EACCES: permission denied"))
            .to_string()
            .contains("Permission denied on remote host"));
        assert!(normalize_remote_fs_error(anyhow!("EISDIR: illegal operation on a directory"))
            .to_string()
            .contains("not a regular file"));
        assert_eq!(
            normalize_remote_fs_error(anyhow!("transient ws closed")).to_string(),
            "transient ws closed"
        );
    }

    #[test]
    fn formats_localized_preview_errors() {
        use crate::i18n::Lang;

        let cases = [
            (
                "Local file not found (it may have been deleted or belongs to another host)",
                "File not found on this machine",
                "本机未找到该文件",
            ),
            (
                "Remote file not found (it may have been deleted or moved)",
                "File not found on remote host",
                "远端主机未找到该文件",
            ),
            (
                "Permission denied when reading local file",
                "Permission denied when reading this file",
                "没有读取该文件的权限",
            ),
            (
                "Permission denied on remote host",
                "Permission denied on remote host",
                "远端主机没有读取该文件的权限",
            ),
            (
                "Path is a directory, not an image file",
                "Path is a directory or not a regular image file",
                "该路径是目录或不是普通图片文件",
            ),
            (
                "Image exceeds 25 MB preview limit (32.4 MB)",
                "Image exceeds 25 MB preview limit (32.4 MB)",
                "图片超过 25 MB 预览大小限制 (32.4 MB)",
            ),
            (
                "Image file is empty",
                "Image file is empty (0 bytes)",
                "图片文件为空（0 字节）",
            ),
            (
                "Unsupported or corrupted image format",
                "Unsupported or corrupted image format",
                "不支持的图片格式或文件已损坏",
            ),
            (
                "herdr-core host is offline",
                "Host is offline or unavailable",
                "主机已离线或不可用",
            ),
            (
                "Timed out reading remote image over SSH",
                "Timed out while loading image",
                "加载图片超时",
            ),
            (
                "HTTP 404 (image not found)",
                "Image URL not found (HTTP 404)",
                "图片链接不存在（HTTP 404）",
            ),
            (
                "HTTP 403 (access forbidden)",
                "Access forbidden for image URL (HTTP 403)",
                "无权访问该图片链接（HTTP 403）",
            ),
            (
                "HTTP 401 (authentication required)",
                "Authentication required for image URL (HTTP 401)",
                "该图片链接需要登录认证（HTTP 401）",
            ),
            (
                "Could not resolve host: cdn.example.com",
                "Could not resolve host: cdn.example.com",
                "无法解析图片域名：cdn.example.com",
            ),
            (
                "TLS certificate verification failed (try enabling Ignore TLS errors in Settings)",
                "TLS certificate verification failed",
                "TLS 证书校验失败",
            ),
        ];

        for (raw, expected_en, expected_zh) in cases {
            let en = format_image_preview_error(raw, Lang::En);
            let zh = format_image_preview_error(raw, Lang::Zh);
            assert!(en.contains(expected_en), "EN mismatch for {raw}: {en}");
            assert!(zh.contains(expected_zh), "ZH mismatch for {raw}: {zh}");
        }
        assert_eq!(
            format_image_preview_error("custom unexpected failure", Lang::Zh),
            "custom unexpected failure"
        );
    }
}
