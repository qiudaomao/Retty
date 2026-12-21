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

#[cfg(feature = "gpui")]
#[derive(Clone)]
pub struct DecodedImagePreview {
    pub image: Arc<RenderImage>,
    pub width: u32,
    pub height: u32,
    pub byte_len: usize,
}

/// Return true if `s` (a path or URL) ends with a supported raster image extension.
pub fn is_image_extension(s: &str) -> bool {
    let trimmed = s.trim();
    let without_frag = trimmed.split('#').next().unwrap_or(trimmed);
    let without_query = without_frag.split('?').next().unwrap_or(without_frag);
    let Some((_, ext)) = without_query.rsplit_once('.') else {
        return false;
    };
    if ext.contains('/') || ext.contains('\\') || ext.len() > 5 {
        return false;
    }
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp" | "ico" | "tif" | "tiff"
    )
}

pub fn is_image_url(url: &str) -> bool {
    let low = url.to_ascii_lowercase();
    (low.starts_with("https://") || low.starts_with("http://")) && is_image_extension(url)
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
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(anyhow!(
            "{}",
            if err.is_empty() {
                "Failed to download image URL".to_string()
            } else {
                err
            }
        ));
    }
    if out.stdout.len() > MAX_PREVIEW_BYTES {
        return Err(anyhow!("Image exceeds 25 MB preview limit"));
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
        let meta = std::fs::metadata(&expanded)
            .with_context(|| format!("Cannot access {}", expanded.display()))?;
        if !meta.is_file() {
            return Err(anyhow!("Not a regular file: {}", expanded.display()));
        }
        if meta.len() as usize > MAX_PREVIEW_BYTES {
            return Err(anyhow!("Image exceeds 25 MB preview limit"));
        }
        std::fs::read(&expanded).with_context(|| format!("Cannot read {}", expanded.display()))
    })
    .await
    .map_err(|e| anyhow!("Read task failed: {e}"))?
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
         if (!(Test-Path -LiteralPath $p -PathType Leaf)) {{ exit 2 }}; \
         $len = (Get-Item -LiteralPath $p).Length; \
         if ($len -gt {MAX_PREVIEW_BYTES}) {{ exit 3 }}; \
         [Convert]::ToBase64String([IO.File]::ReadAllBytes($p))"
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
            2 => Err(anyhow!("Remote file not found: {resolved_path}")),
            3 => Err(anyhow!("Remote image exceeds 25 MB preview limit")),
            _ => Err(anyhow!("Failed to read remote Windows file (exit {code})")),
        };
    }

    let unix_script = format!(
        "p=\"$1\"; case \"$p\" in \"~/\"*) p=\"$HOME/${{p#\\~/}}\" ;; esac; \
         [ -f \"$p\" ] || exit 2; \
         sz=$(wc -c < \"$p\" | tr -d ' '); [ \"$sz\" -le {MAX_PREVIEW_BYTES} ] || exit 3; \
         base64 < \"$p\""
    );
    let (code, out) = client
        .exec_command(&["sh", "-c", &unix_script, "_", resolved_path], 15)
        .await?;
    match code {
        0 => decode_base64_output(&out),
        2 => Err(anyhow!("Remote file not found: {resolved_path}")),
        3 => Err(anyhow!("Remote image exceeds 25 MB preview limit")),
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
                2 => Err(anyhow!("Remote file not found: {resolved_path}")),
                3 => Err(anyhow!("Remote image exceeds 25 MB preview limit")),
                _ => Err(anyhow!("Failed to read remote file (exit {code})")),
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
            Some(2) => Err(anyhow!("Remote file not found: {resolved_path}")),
            Some(3) => Err(anyhow!("Remote image exceeds 25 MB preview limit")),
            _ => {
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
         [ -f \"$p\" ] || exit 2; \
         sz=$(wc -c < \"$p\" | tr -d ' '); [ \"$sz\" -le {MAX_PREVIEW_BYTES} ] || exit 3; \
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
                return Err(anyhow!("Remote image exceeds 25 MB preview limit"));
            }
            Ok(stdout)
        }
        Some(2) => Err(anyhow!("Remote file not found: {resolved_path}")),
        Some(3) => Err(anyhow!("Remote image exceeds 25 MB preview limit")),
        _ => {
            // Fallback for Windows OpenSSH target with a relative path
            let encoded = encode_ps_utf16le_base64(&windows_read_b64_ps_script(resolved_path));
            let wcmd =
                format!("powershell.exe -NoProfile -NonInteractive -EncodedCommand {encoded}");
            if let Ok(Ok((Some(0), wout, _))) = timeout(
                Duration::from_secs(20),
                crate::ssh_russh::exec_output_with_status(ssh_target_raw, &wcmd, max_b64_bytes),
            )
            .await
            {
                return decode_base64_output(&wout);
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
            Some(2) => Err(anyhow!("Remote file not found: {resolved_path}")),
            Some(3) => Err(anyhow!("Remote image exceeds 25 MB preview limit")),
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
         [ -f \"$p\" ] || exit 2; \
         sz=$(wc -c < \"$p\" | tr -d ' '); [ \"$sz\" -le {MAX_PREVIEW_BYTES} ] || exit 3; \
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
                return Err(anyhow!("Remote image exceeds 25 MB preview limit"));
            }
            Ok(out.stdout)
        }
        Some(2) => Err(anyhow!("Remote file not found: {resolved_path}")),
        Some(3) => Err(anyhow!("Remote image exceeds 25 MB preview limit")),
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
}
