// Auto-synced from Chompy's RexGlyphs (CC0 / MIT / ISC; see assets/glyphs/GLYPH-LICENSES.txt).
use gpui::{div, img, px, rgb, rgba, IntoElement, ParentElement, RenderImage, Styled};
use image::imageops::FilterType;
use smallvec::SmallVec;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

static RENDER_SCALE_BITS: AtomicU32 = AtomicU32::new(1.0f32.to_bits());

/// Record the active window's display scale factor (`window.scale_factor()`) so cached glyph
/// bitmaps are pre-downscaled to exact physical pixels for 1x, 1.25x, 1.5x, 2x, etc.
pub fn set_render_scale_factor(scale: f32) {
    let clamped = if scale.is_finite() && (0.5..=8.0).contains(&scale) {
        scale
    } else {
        1.0
    };
    RENDER_SCALE_BITS.store(clamped.to_bits(), Ordering::Relaxed);
}

/// Active display scale factor used when rasterizing/downscaling glyph bitmaps.
pub fn render_scale_factor() -> f32 {
    f32::from_bits(RENDER_SCALE_BITS.load(Ordering::Relaxed))
}

/// Pick a glyph's logical pixel size inside `container_px`.
/// On low-DPI displays (`scale < 1.5`), snaps parity to match `container_px` so centering
/// `(container_px - glyph_px) / 2` lands on an exact integer pixel with zero 0.5px blur.
fn snap_glyph_px(container_px: f32, ratio: f32, scale: f32) -> f32 {
    let mut g = (container_px * ratio).round().max(8.0);
    if scale < 1.5 {
        let c_int = container_px.round() as i32;
        let g_int = g as i32;
        if (c_int - g_int).rem_euclid(2) != 0 {
            if g + 1.0 <= container_px - 2.0 {
                g += 1.0;
            } else if g > 8.0 {
                g -= 1.0;
            }
        }
    }
    g
}

fn target_phys_px(logical_px: f32, scale: f32) -> u32 {
    (logical_px * scale.max(1.0)).round().clamp(8.0, 256.0) as u32
}

/// Premultiplied-alpha Lanczos3 resize into GPUI BGRA pixel order, avoiding dark edge fringes
/// and eliminating GPUI's un-mipmapped multi-x GPU bilinear undersampling.
fn resize_colored_to_bgra(decoded: &image::RgbaImage, target_px: u32) -> Option<image::RgbaImage> {
    let (w, h) = decoded.dimensions();
    if target_px >= w && target_px >= h {
        let mut pixels = decoded.as_raw().clone();
        for px in pixels.chunks_exact_mut(4) {
            px.swap(0, 2);
        }
        return image::RgbaImage::from_raw(w, h, pixels);
    }
    let mut premul = Vec::with_capacity((w as usize) * (h as usize) * 4);
    for px in decoded.as_raw().chunks_exact(4) {
        let a = px[3] as u32;
        premul.push(((px[0] as u32 * a + 127) / 255) as u8);
        premul.push(((px[1] as u32 * a + 127) / 255) as u8);
        premul.push(((px[2] as u32 * a + 127) / 255) as u8);
        premul.push(px[3]);
    }
    let premul_img = image::RgbaImage::from_raw(w, h, premul)?;
    let resized = image::imageops::resize(&premul_img, target_px, target_px, FilterType::Lanczos3);
    let mut pixels = resized.into_raw();
    for px in pixels.chunks_exact_mut(4) {
        let a = px[3] as u32;
        if a == 0 {
            px[0] = 0;
            px[1] = 0;
            px[2] = 0;
        } else {
            let r = ((px[0] as u32 * 255 + a / 2) / a).min(255) as u8;
            let g = ((px[1] as u32 * 255 + a / 2) / a).min(255) as u8;
            let b = ((px[2] as u32 * 255 + a / 2) / a).min(255) as u8;
            px[0] = b;
            px[1] = g;
            px[2] = r;
        }
    }
    image::RgbaImage::from_raw(target_px, target_px, pixels)
}

/// Resize a monochrome template glyph's alpha mask with Lanczos3 and apply `tint_rgb` in BGRA order.
/// At small 1x physical sizes (`<= 18px`), applies a gentle gamma lift so thin 1px strokes remain
/// crisp and bright instead of fading to dim gray.
fn resize_monochrome_to_bgra(
    decoded: &image::RgbaImage,
    target_px: u32,
    tint_rgb: u32,
) -> Option<image::RgbaImage> {
    let (w, h) = decoded.dimensions();
    let tr = ((tint_rgb >> 16) & 0xFF) as u8;
    let tg = ((tint_rgb >> 8) & 0xFF) as u8;
    let tb = (tint_rgb & 0xFF) as u8;

    let (out_w, out_h, alpha_bytes): (u32, u32, Vec<u8>) = if target_px < w || target_px < h {
        let alpha_raw: Vec<u8> = decoded.as_raw().chunks_exact(4).map(|px| px[3]).collect();
        let alpha_img = image::GrayImage::from_raw(w, h, alpha_raw)?;
        let resized = image::imageops::resize(&alpha_img, target_px, target_px, FilterType::Lanczos3);
        (target_px, target_px, resized.into_raw())
    } else {
        (w, h, decoded.as_raw().chunks_exact(4).map(|px| px[3]).collect())
    };

    let boost_thin_strokes = out_w <= 18;
    let mut pixels = Vec::with_capacity((out_w as usize) * (out_h as usize) * 4);
    for a in alpha_bytes {
        let out_a = if boost_thin_strokes && a > 0 && a < 255 {
            ((a as f32 / 255.0).powf(0.82) * 255.0).round().clamp(0.0, 255.0) as u8
        } else {
            a
        };
        pixels.push(tb);
        pixels.push(tg);
        pixels.push(tr);
        pixels.push(out_a);
    }
    image::RgbaImage::from_raw(out_w, out_h, pixels)
}

#[derive(Clone, Copy)]
pub struct GlyphSpec {
    pub name: &'static str,
    pub png: &'static [u8],
    pub colored: bool,
    pub card_bg: Option<u32>,
    pub card_fg: Option<u32>,
}

fn lookup_spec(name: &str) -> Option<GlyphSpec> {
    match name {
        "amp" => Some(GlyphSpec { name: "amp", png: include_bytes!("../../assets/glyphs/rex_glyph_amp.png"), colored: false, card_bg: Some(0xF04838), card_fg: Some(0xFFFFFF) }),
        "android" => Some(GlyphSpec { name: "android", png: include_bytes!("../../assets/glyphs/rex_glyph_android.png"), colored: false, card_bg: Some(0x30B866), card_fg: Some(0xFFFFFF) }),
        "antigravity" => Some(GlyphSpec { name: "antigravity", png: include_bytes!("../../assets/glyphs/rex_glyph_antigravity.png"), colored: false, card_bg: Some(0x3888F8), card_fg: Some(0xFFFFFF) }),
        "apple-container" => Some(GlyphSpec { name: "apple-container", png: include_bytes!("../../assets/glyphs/rex_glyph_apple_container.png"), colored: false, card_bg: Some(0x777B8F), card_fg: Some(0xFFFFFF) }),
        "azure" => Some(GlyphSpec { name: "azure", png: include_bytes!("../../assets/glyphs/rex_glyph_azure.png"), colored: false, card_bg: Some(0x0078D4), card_fg: Some(0xFFFFFF) }),
        "bash" => Some(GlyphSpec { name: "bash", png: include_bytes!("../../assets/glyphs/rex_glyph_bash.png"), colored: false, card_bg: Some(0x2B2D31), card_fg: Some(0xFFFFFF) }),
        "bat" => Some(GlyphSpec { name: "bat", png: include_bytes!("../../assets/glyphs/rex_glyph_bat.png"), colored: false, card_bg: Some(0x31369E), card_fg: Some(0xFFFFFF) }),
        "bazel" => Some(GlyphSpec { name: "bazel", png: include_bytes!("../../assets/glyphs/rex_glyph_bazel.png"), colored: false, card_bg: Some(0x43A047), card_fg: Some(0xFFFFFF) }),
        "boundary" => Some(GlyphSpec { name: "boundary", png: include_bytes!("../../assets/glyphs/rex_glyph_boundary.png"), colored: false, card_bg: Some(0xEC585D), card_fg: Some(0xFFFFFF) }),
        "brew" => Some(GlyphSpec { name: "brew", png: include_bytes!("../../assets/glyphs/rex_glyph_brew.png"), colored: false, card_bg: Some(0xFBB040), card_fg: Some(0x000000) }),
        "browser" => Some(GlyphSpec { name: "browser", png: include_bytes!("../../assets/glyphs/rex_glyph_browser.png"), colored: false, card_bg: Some(0x00A3E0), card_fg: Some(0xFFFFFF) }),
        "btop" => Some(GlyphSpec { name: "btop", png: include_bytes!("../../assets/glyphs/rex_glyph_btop.png"), colored: true, card_bg: Some(0x1E0A08), card_fg: Some(0xFFFFFF) }),
        "buck" => Some(GlyphSpec { name: "buck", png: include_bytes!("../../assets/glyphs/rex_glyph_buck.png"), colored: true, card_bg: Some(0xFFFFFF), card_fg: Some(0x000000) }),
        "buildkite" => Some(GlyphSpec { name: "buildkite", png: include_bytes!("../../assets/glyphs/rex_glyph_buildkite.png"), colored: false, card_bg: Some(0x14CC80), card_fg: Some(0xFFFFFF) }),
        "bun" => Some(GlyphSpec { name: "bun", png: include_bytes!("../../assets/glyphs/rex_glyph_bun.png"), colored: false, card_bg: Some(0x000000), card_fg: Some(0xFFFFFF) }),
        "butler" => Some(GlyphSpec { name: "butler", png: include_bytes!("../../assets/glyphs/rex_glyph_butler.png"), colored: false, card_bg: Some(0xFA5C5C), card_fg: Some(0xFFFFFF) }),
        "caffeinate" => Some(GlyphSpec { name: "caffeinate", png: include_bytes!("../../assets/glyphs/rex_glyph_caffeinate.png"), colored: false, card_bg: Some(0x8B5A3C), card_fg: Some(0xFFFFFF) }),
        "cargo" => Some(GlyphSpec { name: "cargo", png: include_bytes!("../../assets/glyphs/rex_glyph_cargo.png"), colored: false, card_bg: Some(0xCE422B), card_fg: Some(0xFFFFFF) }),
        "clang" => Some(GlyphSpec { name: "clang", png: include_bytes!("../../assets/glyphs/rex_glyph_clang.png"), colored: false, card_bg: Some(0x262D3A), card_fg: Some(0xFFFFFF) }),
        "claude" => Some(GlyphSpec { name: "claude", png: include_bytes!("../../assets/glyphs/rex_glyph_claude.png"), colored: false, card_bg: Some(0xD97757), card_fg: Some(0xFFFFFF) }),
        "cloudflare" => Some(GlyphSpec { name: "cloudflare", png: include_bytes!("../../assets/glyphs/rex_glyph_cloudflare.png"), colored: false, card_bg: Some(0xF38020), card_fg: Some(0xFFFFFF) }),
        "cmd" => Some(GlyphSpec { name: "cmd", png: include_bytes!("../../assets/glyphs/rex_glyph_cmd.png"), colored: false, card_bg: Some(0x2B2D31), card_fg: Some(0xFFFFFF) }),
        "coder" => Some(GlyphSpec { name: "coder", png: include_bytes!("../../assets/glyphs/rex_glyph_coder.png"), colored: false, card_bg: Some(0x090B0B), card_fg: Some(0xFFFFFF) }),
        "codex" => Some(GlyphSpec { name: "codex", png: include_bytes!("../../assets/glyphs/rex_glyph_codex.png"), colored: false, card_bg: Some(0x111111), card_fg: Some(0xFFFFFF) }),
        "consul" => Some(GlyphSpec { name: "consul", png: include_bytes!("../../assets/glyphs/rex_glyph_consul.png"), colored: false, card_bg: Some(0xF24C53), card_fg: Some(0xFFFFFF) }),
        "copilot" => Some(GlyphSpec { name: "copilot", png: include_bytes!("../../assets/glyphs/rex_glyph_copilot.png"), colored: false, card_bg: Some(0x000000), card_fg: Some(0xFFFFFF) }),
        "crush" => Some(GlyphSpec { name: "crush", png: include_bytes!("../../assets/glyphs/rex_glyph_crush.png"), colored: false, card_bg: Some(0x6B50FF), card_fg: Some(0xFFFFFF) }),
        "cursor" => Some(GlyphSpec { name: "cursor", png: include_bytes!("../../assets/glyphs/rex_glyph_cursor.png"), colored: false, card_bg: Some(0x000000), card_fg: Some(0xFFFFFF) }),
        "d2" => Some(GlyphSpec { name: "d2", png: include_bytes!("../../assets/glyphs/rex_glyph_d2.png"), colored: true, card_bg: Some(0xFFFFFF), card_fg: Some(0xFFFFFF) }),
        "dart" => Some(GlyphSpec { name: "dart", png: include_bytes!("../../assets/glyphs/rex_glyph_dart.png"), colored: false, card_bg: Some(0x0175C2), card_fg: Some(0xFFFFFF) }),
        "datadog" => Some(GlyphSpec { name: "datadog", png: include_bytes!("../../assets/glyphs/rex_glyph_datadog.png"), colored: false, card_bg: Some(0x632CA6), card_fg: Some(0xFFFFFF) }),
        "devin" => Some(GlyphSpec { name: "devin", png: include_bytes!("../../assets/glyphs/rex_glyph_devin.png"), colored: false, card_bg: Some(0x20C098), card_fg: Some(0xFFFFFF) }),
        "docker" => Some(GlyphSpec { name: "docker", png: include_bytes!("../../assets/glyphs/rex_glyph_docker.png"), colored: false, card_bg: Some(0x2496ED), card_fg: Some(0xFFFFFF) }),
        "dotnet" => Some(GlyphSpec { name: "dotnet", png: include_bytes!("../../assets/glyphs/rex_glyph_dotnet.png"), colored: false, card_bg: Some(0x512BD4), card_fg: Some(0xFFFFFF) }),
        "droid" => Some(GlyphSpec { name: "droid", png: include_bytes!("../../assets/glyphs/rex_glyph_droid.png"), colored: false, card_bg: Some(0x000000), card_fg: Some(0xFFFFFF) }),
        "elixir" => Some(GlyphSpec { name: "elixir", png: include_bytes!("../../assets/glyphs/rex_glyph_elixir.png"), colored: false, card_bg: Some(0x8847B9), card_fg: Some(0xFFFFFF) }),
        "emacs" => Some(GlyphSpec { name: "emacs", png: include_bytes!("../../assets/glyphs/rex_glyph_emacs.png"), colored: false, card_bg: Some(0x7F5AB6), card_fg: Some(0xFFFFFF) }),
        "expo" => Some(GlyphSpec { name: "expo", png: include_bytes!("../../assets/glyphs/rex_glyph_expo.png"), colored: false, card_bg: Some(0x1C2024), card_fg: Some(0xFFFFFF) }),
        "fish" => Some(GlyphSpec { name: "fish", png: include_bytes!("../../assets/glyphs/rex_glyph_fish.png"), colored: false, card_bg: Some(0x2B2D31), card_fg: Some(0xFFFFFF) }),
        "flutter" => Some(GlyphSpec { name: "flutter", png: include_bytes!("../../assets/glyphs/rex_glyph_flutter.png"), colored: false, card_bg: Some(0x02569B), card_fg: Some(0xFFFFFF) }),
        "fx" => Some(GlyphSpec { name: "fx", png: include_bytes!("../../assets/glyphs/rex_glyph_fx.png"), colored: false, card_bg: Some(0x1E1E1E), card_fg: Some(0xF5C542) }),
        "gemini" => Some(GlyphSpec { name: "gemini", png: include_bytes!("../../assets/glyphs/rex_glyph_gemini.png"), colored: false, card_bg: Some(0x8E75B2), card_fg: Some(0xFFFFFF) }),
        "git" => Some(GlyphSpec { name: "git", png: include_bytes!("../../assets/glyphs/rex_glyph_git.png"), colored: false, card_bg: Some(0xF03C2E), card_fg: Some(0xFFFFFF) }),
        "gitchanges" => Some(GlyphSpec { name: "gitchanges", png: include_bytes!("../../assets/glyphs/rex_glyph_gitchanges.png"), colored: false, card_bg: Some(0x3FB950), card_fg: Some(0xFFFFFF) }),
        "github" => Some(GlyphSpec { name: "github", png: include_bytes!("../../assets/glyphs/rex_glyph_github.png"), colored: false, card_bg: Some(0x181717), card_fg: Some(0xFFFFFF) }),
        "gitlab" => Some(GlyphSpec { name: "gitlab", png: include_bytes!("../../assets/glyphs/rex_glyph_gitlab.png"), colored: false, card_bg: Some(0xFC6D26), card_fg: Some(0xFFFFFF) }),
        "gnu" => Some(GlyphSpec { name: "gnu", png: include_bytes!("../../assets/glyphs/rex_glyph_gnu.png"), colored: false, card_bg: Some(0xA42E2B), card_fg: Some(0xFFFFFF) }),
        "go" => Some(GlyphSpec { name: "go", png: include_bytes!("../../assets/glyphs/rex_glyph_go.png"), colored: false, card_bg: Some(0x00ADD8), card_fg: Some(0xFFFFFF) }),
        "grok" => Some(GlyphSpec { name: "grok", png: include_bytes!("../../assets/glyphs/rex_glyph_grok.png"), colored: false, card_bg: Some(0x000000), card_fg: Some(0xFFFFFF) }),
        "herdr" => Some(GlyphSpec { name: "herdr", png: include_bytes!("../../assets/glyphs/rex_glyph_herdr.png"), colored: false, card_bg: Some(0xDF7334), card_fg: Some(0xFFFFFF) }),
        "hermes" => Some(GlyphSpec { name: "hermes", png: include_bytes!("../../assets/glyphs/rex_glyph_hermes.png"), colored: false, card_bg: Some(0x5B46E8), card_fg: Some(0xFFFFFF) }),
        "heroku" => Some(GlyphSpec { name: "heroku", png: include_bytes!("../../assets/glyphs/rex_glyph_heroku.png"), colored: true, card_bg: Some(0xFFFFFF), card_fg: Some(0x000000) }),
        "homey" => Some(GlyphSpec { name: "homey", png: include_bytes!("../../assets/glyphs/rex_glyph_homey.png"), colored: true, card_bg: Some(0xFFFFFF), card_fg: Some(0xFFFFFF) }),
        "htop" => Some(GlyphSpec { name: "htop", png: include_bytes!("../../assets/glyphs/rex_glyph_htop.png"), colored: false, card_bg: Some(0x009020), card_fg: Some(0xFFFFFF) }),
        "hugging-face" => Some(GlyphSpec { name: "hugging-face", png: include_bytes!("../../assets/glyphs/rex_glyph_hugging_face.png"), colored: false, card_bg: Some(0xFFD21E), card_fg: Some(0x000000) }),
        "hunk" => Some(GlyphSpec { name: "hunk", png: include_bytes!("../../assets/glyphs/rex_glyph_hunk.png"), colored: false, card_bg: Some(0x2B2D31), card_fg: Some(0xFFFFFF) }),
        "hx" => Some(GlyphSpec { name: "hx", png: include_bytes!("../../assets/glyphs/rex_glyph_hx.png"), colored: false, card_bg: Some(0x281733), card_fg: Some(0xFFFFFF) }),
        "inspector" => Some(GlyphSpec { name: "inspector", png: include_bytes!("../../assets/glyphs/rex_glyph_inspector.png"), colored: false, card_bg: Some(0x366FFF), card_fg: Some(0xFFFFFF) }),
        "jj" => Some(GlyphSpec { name: "jj", png: include_bytes!("../../assets/glyphs/rex_glyph_jj.png"), colored: true, card_bg: Some(0xA9BEDD), card_fg: Some(0xFFFFFF) }),
        "jupyter" => Some(GlyphSpec { name: "jupyter", png: include_bytes!("../../assets/glyphs/rex_glyph_jupyter.png"), colored: false, card_bg: Some(0xF37626), card_fg: Some(0xFFFFFF) }),
        "k9s" => Some(GlyphSpec { name: "k9s", png: include_bytes!("../../assets/glyphs/rex_glyph_k9s.png"), colored: true, card_bg: Some(0xFFFFFF), card_fg: Some(0xFFFFFF) }),
        "kakoune" => Some(GlyphSpec { name: "kakoune", png: include_bytes!("../../assets/glyphs/rex_glyph_kakoune.png"), colored: true, card_bg: Some(0x1E1E1E), card_fg: Some(0xFFFFFF) }),
        "kiro" => Some(GlyphSpec { name: "kiro", png: include_bytes!("../../assets/glyphs/rex_glyph_kiro.png"), colored: false, card_bg: Some(0x9040F8), card_fg: Some(0xFFFFFF) }),
        "kube" => Some(GlyphSpec { name: "kube", png: include_bytes!("../../assets/glyphs/rex_glyph_kube.png"), colored: false, card_bg: Some(0x326CE5), card_fg: Some(0xFFFFFF) }),
        "leaf" => Some(GlyphSpec { name: "leaf", png: include_bytes!("../../assets/glyphs/rex_glyph_leaf.png"), colored: true, card_bg: Some(0x0B1E17), card_fg: Some(0xFFFFFF) }),
        "llama-cpp" => Some(GlyphSpec { name: "llama-cpp", png: include_bytes!("../../assets/glyphs/rex_glyph_llama_cpp.png"), colored: false, card_bg: Some(0x1F1F1F), card_fg: Some(0xFFFFFF) }),
        "log" => Some(GlyphSpec { name: "log", png: include_bytes!("../../assets/glyphs/rex_glyph_log.png"), colored: false, card_bg: Some(0x5B6770), card_fg: Some(0xFFFFFF) }),
        "mastra" => Some(GlyphSpec { name: "mastra", png: include_bytes!("../../assets/glyphs/rex_glyph_mastra.png"), colored: false, card_bg: Some(0x000000), card_fg: Some(0xFFFFFF) }),
        "meta" => Some(GlyphSpec { name: "meta", png: include_bytes!("../../assets/glyphs/rex_glyph_meta.png"), colored: false, card_bg: Some(0x0467DF), card_fg: Some(0xFFFFFF) }),
        "minimal" => Some(GlyphSpec { name: "minimal", png: include_bytes!("../../assets/glyphs/rex_glyph_minimal.png"), colored: false, card_bg: Some(0x2B2D31), card_fg: Some(0xFFFFFF) }),
        "mistral" => Some(GlyphSpec { name: "mistral", png: include_bytes!("../../assets/glyphs/rex_glyph_mistral.png"), colored: false, card_bg: Some(0xFA520F), card_fg: Some(0xFFFFFF) }),
        "modal" => Some(GlyphSpec { name: "modal", png: include_bytes!("../../assets/glyphs/rex_glyph_modal.png"), colored: false, card_bg: Some(0x7FEE64), card_fg: Some(0x000000) }),
        "mole" => Some(GlyphSpec { name: "mole", png: include_bytes!("../../assets/glyphs/rex_glyph_mole.png"), colored: false, card_bg: Some(0x8B6F47), card_fg: Some(0xFFFFFF) }),
        "moon" => Some(GlyphSpec { name: "moon", png: include_bytes!("../../assets/glyphs/rex_glyph_moon.png"), colored: false, card_bg: Some(0x6F53F3), card_fg: Some(0xFFFFFF) }),
        "neovim" => Some(GlyphSpec { name: "neovim", png: include_bytes!("../../assets/glyphs/rex_glyph_neovim.png"), colored: false, card_bg: Some(0x57A143), card_fg: Some(0xFFFFFF) }),
        "nextflow" => Some(GlyphSpec { name: "nextflow", png: include_bytes!("../../assets/glyphs/rex_glyph_nextflow.png"), colored: false, card_bg: Some(0x0DC09D), card_fg: Some(0xFFFFFF) }),
        "nix" => Some(GlyphSpec { name: "nix", png: include_bytes!("../../assets/glyphs/rex_glyph_nix.png"), colored: false, card_bg: Some(0x5277C3), card_fg: Some(0xFFFFFF) }),
        "node" => Some(GlyphSpec { name: "node", png: include_bytes!("../../assets/glyphs/rex_glyph_node.png"), colored: false, card_bg: Some(0x5FA04E), card_fg: Some(0xFFFFFF) }),
        "nomad" => Some(GlyphSpec { name: "nomad", png: include_bytes!("../../assets/glyphs/rex_glyph_nomad.png"), colored: false, card_bg: Some(0x00CA8E), card_fg: Some(0xFFFFFF) }),
        "nushell" => Some(GlyphSpec { name: "nushell", png: include_bytes!("../../assets/glyphs/rex_glyph_nushell.png"), colored: false, card_bg: Some(0x2B2D31), card_fg: Some(0xFFFFFF) }),
        "ollama" => Some(GlyphSpec { name: "ollama", png: include_bytes!("../../assets/glyphs/rex_glyph_ollama.png"), colored: false, card_bg: Some(0x000000), card_fg: Some(0xFFFFFF) }),
        "openclaw" => Some(GlyphSpec { name: "openclaw", png: include_bytes!("../../assets/glyphs/rex_glyph_openclaw.png"), colored: false, card_bg: Some(0xC83030), card_fg: Some(0xFFFFFF) }),
        "opencode" => Some(GlyphSpec { name: "opencode", png: include_bytes!("../../assets/glyphs/rex_glyph_opencode.png"), colored: false, card_bg: Some(0x000000), card_fg: Some(0xFFFFFF) }),
        "oxide" => Some(GlyphSpec { name: "oxide", png: include_bytes!("../../assets/glyphs/rex_glyph_oxide.png"), colored: false, card_bg: Some(0x48D597), card_fg: Some(0x0B1F14) }),
        "packer" => Some(GlyphSpec { name: "packer", png: include_bytes!("../../assets/glyphs/rex_glyph_packer.png"), colored: false, card_bg: Some(0x02A8EF), card_fg: Some(0xFFFFFF) }),
        "php" => Some(GlyphSpec { name: "php", png: include_bytes!("../../assets/glyphs/rex_glyph_php.png"), colored: false, card_bg: Some(0x777BB4), card_fg: Some(0xFFFFFF) }),
        "pi" => Some(GlyphSpec { name: "pi", png: include_bytes!("../../assets/glyphs/rex_glyph_pi.png"), colored: false, card_bg: Some(0x000000), card_fg: Some(0xFFFFFF) }),
        "pnpm" => Some(GlyphSpec { name: "pnpm", png: include_bytes!("../../assets/glyphs/rex_glyph_pnpm.png"), colored: false, card_bg: Some(0xF69220), card_fg: Some(0xFFFFFF) }),
        "podman" => Some(GlyphSpec { name: "podman", png: include_bytes!("../../assets/glyphs/rex_glyph_podman.png"), colored: false, card_bg: Some(0x892CA0), card_fg: Some(0xFFFFFF) }),
        "poolside-icon" => Some(GlyphSpec { name: "poolside-icon", png: include_bytes!("../../assets/glyphs/rex_glyph_poolside_icon.png"), colored: false, card_bg: Some(0x111111), card_fg: Some(0xFFFFFF) }),
        "postgres" => Some(GlyphSpec { name: "postgres", png: include_bytes!("../../assets/glyphs/rex_glyph_postgres.png"), colored: false, card_bg: Some(0x4169E1), card_fg: Some(0xFFFFFF) }),
        "prime-agent" => Some(GlyphSpec { name: "prime-agent", png: include_bytes!("../../assets/glyphs/rex_glyph_prime_agent.png"), colored: false, card_bg: Some(0x111111), card_fg: Some(0xFFFFFF) }),
        "proto" => Some(GlyphSpec { name: "proto", png: include_bytes!("../../assets/glyphs/rex_glyph_proto.png"), colored: false, card_bg: Some(0x6F53F3), card_fg: Some(0xFFFFFF) }),
        "proton-drive" => Some(GlyphSpec { name: "proton-drive", png: include_bytes!("../../assets/glyphs/rex_glyph_proton_drive.png"), colored: false, card_bg: Some(0xEB508D), card_fg: Some(0xFFFFFF) }),
        "proton-pass" => Some(GlyphSpec { name: "proton-pass", png: include_bytes!("../../assets/glyphs/rex_glyph_proton_pass.png"), colored: false, card_bg: Some(0x6D4AFF), card_fg: Some(0xFFFFFF) }),
        "pwsh" => Some(GlyphSpec { name: "pwsh", png: include_bytes!("../../assets/glyphs/rex_glyph_pwsh.png"), colored: false, card_bg: Some(0x2B2D31), card_fg: Some(0xFFFFFF) }),
        "python" => Some(GlyphSpec { name: "python", png: include_bytes!("../../assets/glyphs/rex_glyph_python.png"), colored: false, card_bg: Some(0x3776AB), card_fg: Some(0xFFFFFF) }),
        "railway" => Some(GlyphSpec { name: "railway", png: include_bytes!("../../assets/glyphs/rex_glyph_railway.png"), colored: false, card_bg: Some(0x0B0D0E), card_fg: Some(0xFFFFFF) }),
        "rclone" => Some(GlyphSpec { name: "rclone", png: include_bytes!("../../assets/glyphs/rex_glyph_rclone.png"), colored: false, card_bg: Some(0x3F79AD), card_fg: Some(0xFFFFFF) }),
        "render" => Some(GlyphSpec { name: "render", png: include_bytes!("../../assets/glyphs/rex_glyph_render.png"), colored: false, card_bg: Some(0x000000), card_fg: Some(0xFFFFFF) }),
        "rex" => Some(GlyphSpec { name: "rex", png: include_bytes!("../../assets/glyphs/rex_glyph_rex.png"), colored: false, card_bg: Some(0x2B2D31), card_fg: Some(0xFFFFFF) }),
        "ruby" => Some(GlyphSpec { name: "ruby", png: include_bytes!("../../assets/glyphs/rex_glyph_ruby.png"), colored: false, card_bg: Some(0xCC342D), card_fg: Some(0xFFFFFF) }),
        "rust" => Some(GlyphSpec { name: "rust", png: include_bytes!("../../assets/glyphs/rex_glyph_rust.png"), colored: false, card_bg: Some(0x000000), card_fg: Some(0xFFFFFF) }),
        "sanity" => Some(GlyphSpec { name: "sanity", png: include_bytes!("../../assets/glyphs/rex_glyph_sanity.png"), colored: false, card_bg: Some(0x0D0E12), card_fg: Some(0xFFFFFF) }),
        "shopify" => Some(GlyphSpec { name: "shopify", png: include_bytes!("../../assets/glyphs/rex_glyph_shopify.png"), colored: false, card_bg: Some(0x7AB55C), card_fg: Some(0xFFFFFF) }),
        "sleep" => Some(GlyphSpec { name: "sleep", png: include_bytes!("../../assets/glyphs/rex_glyph_sleep.png"), colored: false, card_bg: Some(0x3C3F8F), card_fg: Some(0xFFFFFF) }),
        "sqlite" => Some(GlyphSpec { name: "sqlite", png: include_bytes!("../../assets/glyphs/rex_glyph_sqlite.png"), colored: false, card_bg: Some(0x003B57), card_fg: Some(0xFFFFFF) }),
        "ssh" => Some(GlyphSpec { name: "ssh", png: include_bytes!("../../assets/glyphs/rex_glyph_ssh.png"), colored: false, card_bg: Some(0x0D9488), card_fg: Some(0xFFFFFF) }),
        "stripe" => Some(GlyphSpec { name: "stripe", png: include_bytes!("../../assets/glyphs/rex_glyph_stripe.png"), colored: false, card_bg: Some(0x635BFF), card_fg: Some(0xFFFFFF) }),
        "swift" => Some(GlyphSpec { name: "swift", png: include_bytes!("../../assets/glyphs/rex_glyph_swift.png"), colored: false, card_bg: Some(0xF05138), card_fg: Some(0xFFFFFF) }),
        "tailscale" => Some(GlyphSpec { name: "tailscale", png: include_bytes!("../../assets/glyphs/rex_glyph_tailscale.png"), colored: false, card_bg: Some(0x242424), card_fg: Some(0xFFFFFF) }),
        "task" => Some(GlyphSpec { name: "task", png: include_bytes!("../../assets/glyphs/rex_glyph_task.png"), colored: false, card_bg: Some(0x29BEB0), card_fg: Some(0xFFFFFF) }),
        "terminal" => Some(GlyphSpec { name: "terminal", png: include_bytes!("../../assets/glyphs/rex_glyph_terminal.png"), colored: false, card_bg: Some(0x2B2D31), card_fg: Some(0xFFFFFF) }),
        "terraform" => Some(GlyphSpec { name: "terraform", png: include_bytes!("../../assets/glyphs/rex_glyph_terraform.png"), colored: false, card_bg: Some(0x844FBA), card_fg: Some(0xFFFFFF) }),
        "tmux" => Some(GlyphSpec { name: "tmux", png: include_bytes!("../../assets/glyphs/rex_glyph_tmux.png"), colored: false, card_bg: Some(0x1BB91F), card_fg: Some(0xFFFFFF) }),
        "top" => Some(GlyphSpec { name: "top", png: include_bytes!("../../assets/glyphs/rex_glyph_top.png"), colored: false, card_bg: Some(0x2B2D31), card_fg: Some(0x98E491) }),
        "uv" => Some(GlyphSpec { name: "uv", png: include_bytes!("../../assets/glyphs/rex_glyph_uv.png"), colored: false, card_bg: Some(0xDE5FE9), card_fg: Some(0xFFFFFF) }),
        "vagrant" => Some(GlyphSpec { name: "vagrant", png: include_bytes!("../../assets/glyphs/rex_glyph_vagrant.png"), colored: false, card_bg: Some(0x1868F2), card_fg: Some(0xFFFFFF) }),
        "vakna" => Some(GlyphSpec { name: "vakna", png: include_bytes!("../../assets/glyphs/rex_glyph_vakna.png"), colored: false, card_bg: Some(0xF59E0B), card_fg: Some(0xFFFFFF) }),
        "vault" => Some(GlyphSpec { name: "vault", png: include_bytes!("../../assets/glyphs/rex_glyph_vault.png"), colored: false, card_bg: Some(0xFFEC6E), card_fg: Some(0x000000) }),
        "vercel" => Some(GlyphSpec { name: "vercel", png: include_bytes!("../../assets/glyphs/rex_glyph_vercel.png"), colored: false, card_bg: Some(0x000000), card_fg: Some(0xFFFFFF) }),
        "vim" => Some(GlyphSpec { name: "vim", png: include_bytes!("../../assets/glyphs/rex_glyph_vim.png"), colored: false, card_bg: Some(0x019733), card_fg: Some(0xFFFFFF) }),
        "vite" => Some(GlyphSpec { name: "vite", png: include_bytes!("../../assets/glyphs/rex_glyph_vite.png"), colored: false, card_bg: Some(0x9135FF), card_fg: Some(0xFFFFFF) }),
        "vite-plus" => Some(GlyphSpec { name: "vite-plus", png: include_bytes!("../../assets/glyphs/rex_glyph_vite_plus.png"), colored: false, card_bg: Some(0x9135FF), card_fg: Some(0xFFFFFF) }),
        "waypoint" => Some(GlyphSpec { name: "waypoint", png: include_bytes!("../../assets/glyphs/rex_glyph_waypoint.png"), colored: true, card_bg: Some(0xFFFFFF), card_fg: Some(0x000000) }),
        "yazi" => Some(GlyphSpec { name: "yazi", png: include_bytes!("../../assets/glyphs/rex_glyph_yazi.png"), colored: true, card_bg: Some(0x1E1E1E), card_fg: Some(0xFFFFFF) }),
        "zellij" => Some(GlyphSpec { name: "zellij", png: include_bytes!("../../assets/glyphs/rex_glyph_zellij.png"), colored: true, card_bg: Some(0x181924), card_fg: Some(0xFFFFFF) }),
        "zig" => Some(GlyphSpec { name: "zig", png: include_bytes!("../../assets/glyphs/rex_glyph_zig.png"), colored: false, card_bg: Some(0xF7A41D), card_fg: Some(0x000000) }),
        "zsh" => Some(GlyphSpec { name: "zsh", png: include_bytes!("../../assets/glyphs/rex_glyph_zsh.png"), colored: false, card_bg: Some(0x2B2D31), card_fg: Some(0xFFFFFF) }),
        _ => None,
    }
}

const GENERIC_SHELLS: &[&str] = &[
    "sh", "ash", "dash", "ksh", "csh", "tcsh", "login", "su", "elvish", "xonsh", "conhost", "openconsole",
];

/// Resolve a process/agent name into its canonical Rex glyph name (None = unknown program).
pub fn resolve_glyph_name(program: &str) -> Option<&'static str> {
    let raw = program
        .trim()
        .trim_matches(|c| c == '"' || c == '\'')
        .to_ascii_lowercase();
    let base = raw
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("")
        .trim_matches(|c| c == '"' || c == '\'')
        .trim_start_matches('-');
    let p = base
        .strip_suffix(".exe")
        .or_else(|| base.strip_suffix(".cmd"))
        .or_else(|| base.strip_suffix(".bat"))
        .or_else(|| base.strip_suffix(".com"))
        .unwrap_or(base);
    if p.is_empty() {
        return None;
    }
    if p == "zsh" || p.starts_with("zsh-") {
        return Some("zsh");
    }
    if p == "bash" || p.starts_with("bash-") || p == "rbash" || p == "git-bash" {
        return Some("bash");
    }
    if p == "fish" {
        return Some("fish");
    }
    if p == "nu" || p == "nushell" {
        return Some("nushell");
    }
    if p == "pwsh"
        || p.starts_with("pwsh-")
        || p.starts_with("pwsh_")
        || p == "powershell"
        || p.starts_with("powershell-")
        || p.starts_with("powershell_")
        || p == "windows powershell"
    {
        return Some("pwsh");
    }
    if p == "cmd" || p == "command prompt" {
        return Some("cmd");
    }
    if GENERIC_SHELLS.contains(&p) {
        return Some("terminal");
    }
    if p.starts_with("claude") {
        return Some("claude");
    }
    if p == "omp"
        || p.starts_with("omp-")
        || p == "oh-my-pi"
        || p == "oh_my_pi"
        || p == "pi"
        || p.starts_with("pi-")
        || p.starts_with("pi_")
    {
        return Some("pi");
    }
    if p == "hermes" || p.starts_with("hermes-") || p.starts_with("hermes_") {
        return Some("hermes");
    }
    if p == "agy" || p.starts_with("agy-") || p.starts_with("antigravity") {
        return Some("antigravity");
    }
    if p == "gemini" || p.starts_with("gemini-") || p.starts_with("gemini_") {
        return Some("gemini");
    }
    if p == "codex" || p.starts_with("codex-") || p.starts_with("codex_") || p == "openai-codex" {
        return Some("codex");
    }
    if p == "opencode"
        || p.starts_with("opencode-")
        || p.starts_with("opencode_")
        || p == "open-code"
    {
        return Some("opencode");
    }
    if p == "openclaw"
        || p.starts_with("openclaw-")
        || p == "open-claw"
        || p == "clawdbot"
        || p == "moltbot"
    {
        return Some("openclaw");
    }
    if p == "amp" || p == "ampcode" || p == "amp-code" || p.starts_with("amp-") {
        return Some("amp");
    }
    if p == "cursor" || p.starts_with("cursor-") {
        return Some("cursor");
    }
    if p == "copilot" || p.starts_with("github-copilot") || p.starts_with("copilot-") {
        return Some("copilot");
    }
    if p == "crush" || p.starts_with("crush-") {
        return Some("crush");
    }
    if p == "devin" || p.starts_with("devin-") {
        return Some("devin");
    }
    if p == "droid" || p == "factory-droid" || p == "factory" || p.starts_with("droid-") {
        return Some("droid");
    }
    if p == "grok" || p.starts_with("grok-") {
        return Some("grok");
    }
    if p == "kiro" || p.starts_with("kiro-") {
        return Some("kiro");
    }
    if p == "mistral" || p == "vibe" || p == "vibe-cli" || p.starts_with("mistral-") {
        return Some("mistral");
    }
    if p == "poolside" || p.starts_with("poolside-") || p == "poolside-icon" {
        return Some("poolside-icon");
    }
    if p == "prime-agent" || p == "prime_agent" {
        return Some("prime-agent");
    }
    if p == "mastra" || p.starts_with("mastra-") {
        return Some("mastra");
    }
    if p.starts_with("jupyter") {
        return Some("jupyter");
    }
    if p.starts_with("llama-") {
        return Some("llama-cpp");
    }
    if p.starts_with("python") || p == "pypy" || p == "pypy3" {
        return Some("python");
    }
    if p == "leaf" || p.starts_with("leaf-") || p.starts_with("leafmc") {
        return Some("leaf");
    }
    if p == "ssh"
        || p.starts_with("ssh-")
        || p == "autossh"
        || p == "sftp"
        || p == "scp"
        || p == "mosh"
        || p == "mosh-client"
    {
        return Some("ssh");
    }
    if p == "adb"
        || p.starts_with("adb-")
        || p.starts_with("adb_")
        || p == "fastboot"
        || p == "scrcpy"
        || p == "pidcat"
        || p == "logcat"
        || p == "aapt"
        || p == "aapt2"
        || p == "apkanalyzer"
        || p == "avdmanager"
        || p == "sdkmanager"
        || p == "bundletool"
    {
        return Some("android");
    }
    if p == "tmux"
        || p.starts_with("tmux-")
        || p.starts_with("tmux_")
        || p == "tmuxp"
        || p == "tmuxinator"
    {
        return Some("tmux");
    }
    if p == "herdr"
        || p.starts_with("herdr-")
        || p.starts_with("herdr_")
        || p == "herdrd"
        || p == "sheprd"
        || p.starts_with("sheprd-")
        || p.starts_with("sheprd_")
    {
        return Some("herdr");
    }
    if p == "zellij" || p.starts_with("zellij-") || p.starts_with("zellij_") {
        return Some("zellij");
    }
    if p == "cargo" || p.starts_with("cargo-") {
        return lookup_spec("cargo")
            .or_else(|| lookup_spec("rust"))
            .map(|s| s.name);
    }
    if p == "rustc"
        || p == "rustup"
        || p == "rustfmt"
        || p == "rustdoc"
        || p == "clippy-driver"
        || p.starts_with("rust-")
    {
        return lookup_spec("rustc")
            .or_else(|| lookup_spec("rust"))
            .map(|s| s.name);
    }
    let aliased = match p {
        "claude-code" => "claude",
        "nvim" => "neovim",
        "vi" | "gvim" | "vimdiff" => "vim",
        "emacsclient" => "emacs",
        "helix" => "hx",
        "kak" => "kakoune",
        "ipython" | "pytest" | "pip" | "pip3" | "poetry" | "pdm" | "ruff" => "python",
        "nodejs" | "npm" | "npx" | "yarn" | "deno" | "tsx" | "ts-node" => "node",
        "pnpx" => "pnpm",
        "bunx" => "bun",
        "lazygit" | "tig" => "git",
        "gh" | "gh-dash" => "github",
        "glab" => "gitlab",
        "lazydocker" | "docker-compose" => "docker",
        "kubectl" | "helm" | "kubectx" | "kubens" => "kube",
        "irb" | "bundle" | "rails" => "ruby",
        "iex" | "mix" => "elixir",
        "uvx" => "uv",
        "sqlite3" => "sqlite",
        "psql" | "pgcli" => "postgres",
        "wrangler" => "cloudflare",
        "cursor-agent" => "cursor",
        "kiro-cli" => "kiro",
        "buck2" => "buck",
        "tofu" => "terraform",
        "delta" | "diff" => "hunk",
        "tail" | "less" => "log",
        "glances" => "top",
        "bpytop" => "btop",
        "batcat" => "bat",
        "ya" => "yazi",
        "clang++" | "gcc" | "g++" | "cc" | "c++" => "clang",
        "gofmt" | "gopls" => "go",
        other => other,
    };
    lookup_spec(aliased).map(|s| s.name)
}

fn cached_glyph_image_at_size(
    spec: GlyphSpec,
    tint_rgb: u32,
    target_px: u32,
) -> Option<Arc<RenderImage>> {
    static CACHE: OnceLock<Mutex<HashMap<(&'static str, u32, u32), Arc<RenderImage>>>> =
        OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let tint_key = if spec.colored { 0xFFFF_FFFF } else { tint_rgb };
    let size_key = target_px.clamp(8, 256);
    if let Ok(map) = cache.lock() {
        if let Some(hit) = map.get(&(spec.name, tint_key, size_key)) {
            return Some(hit.clone());
        }
    }
    let decoded = image::load_from_memory_with_format(spec.png, image::ImageFormat::Png)
        .ok()?
        .to_rgba8();
    let buf = if spec.colored {
        resize_colored_to_bgra(&decoded, size_key)?
    } else {
        resize_monochrome_to_bgra(&decoded, size_key, tint_rgb)?
    };
    let ri = Arc::new(RenderImage::new(SmallVec::from_elem(image::Frame::new(buf), 1)));
    if let Ok(mut map) = cache.lock() {
        map.insert((spec.name, tint_key, size_key), ri.clone());
    }
    Some(ri)
}

fn cached_glyph_image(spec: GlyphSpec, tint_rgb: u32, logical_px: f32) -> Option<Arc<RenderImage>> {
    let target_px = target_phys_px(logical_px, render_scale_factor());
    cached_glyph_image_at_size(spec, tint_rgb, target_px)
}

/// Render a standalone monochrome template glyph (e.g. `"github"`) tinted to `tint_rgb`, without a card tile.
pub fn rex_tinted_glyph(name: &str, size_px: f32, tint_rgb: u32) -> impl IntoElement {
    let scale = render_scale_factor();
    let snapped_size = if scale < 1.5 { size_px.round() } else { size_px };
    let mut wrap = div()
        .w(px(snapped_size))
        .h(px(snapped_size))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center();
    if let Some(spec) = lookup_spec(name) {
        if let Some(ri) = cached_glyph_image(spec, tint_rgb, snapped_size) {
            wrap = wrap.child(img(ri).w(px(snapped_size)).h(px(snapped_size)));
        }
    }
    wrap
}

/// Render a single Rex brand program icon card (e.g. Claude orange, Antigravity blue, Neovim green, etc.).
pub fn rex_program_icon(
    program: &str,
    size_px: f32,
    plain_tile_bg: u32,
    plain_tile_fg: u32,
) -> impl IntoElement {
    let scale = render_scale_factor();
    let resolved = resolve_glyph_name(program);
    let terminal_spec = lookup_spec("terminal").unwrap();
    let (spec, bg, fg) = match resolved.and_then(lookup_spec) {
        Some(s) => (
            s,
            s.card_bg.unwrap_or(plain_tile_bg),
            s.card_fg.unwrap_or(plain_tile_fg),
        ),
        None => (terminal_spec, plain_tile_bg, plain_tile_fg),
    };
    let tile_px = if scale < 1.5 { size_px.round() } else { size_px };
    let glyph_px = snap_glyph_px(tile_px, 0.68, scale);
    let radius = (tile_px * 0.27).max(3.5);
    let mut tile = div()
        .w(px(tile_px))
        .h(px(tile_px))
        .rounded(px(radius))
        .bg(rgb(bg))
        .flex()
        .items_center()
        .justify_center()
        .flex_shrink_0();
    if let Some(ri) = cached_glyph_image(spec, fg, glyph_px) {
        tile = tile.child(img(ri).w(px(glyph_px)).h(px(glyph_px)));
    }
    tile
}

/// Render a lifted Rex brand icon card nestled in a pane's top-left notched corner pocket,
/// complete with subtle bezel/shadow and optional Rex top-right status dot badge.
pub fn rex_pane_corner_icon(
    program: &str,
    size_px: f32,
    dark: bool,
    plain_tile_bg: u32,
    plain_tile_fg: u32,
    status_badge_rgb: Option<u32>,
) -> impl IntoElement {
    let scale = render_scale_factor();
    let resolved = resolve_glyph_name(program);
    let terminal_spec = lookup_spec("terminal").unwrap();
    let (spec, bg, fg) = match resolved.and_then(lookup_spec) {
        Some(s) => (
            s,
            s.card_bg.unwrap_or(plain_tile_bg),
            s.card_fg.unwrap_or(plain_tile_fg),
        ),
        None => (terminal_spec, plain_tile_bg, plain_tile_fg),
    };
    let tile_px = if scale < 1.5 { size_px.round() } else { size_px };
    let glyph_px = snap_glyph_px(tile_px, 0.64, scale);
    let radius = (tile_px * 0.27).clamp(5.0, 7.0);
    let (badge_outer, badge_inner, badge_offset) = if scale < 1.5 {
        let outer = (tile_px * 0.41).clamp(8.0, 10.0).round();
        let inner = (outer - 4.0).max(4.0);
        let off = -(outer * 0.22).round();
        (outer, inner, off)
    } else {
        let outer = (tile_px * 0.41).clamp(8.5, 10.5);
        let inner = (outer - 3.2).max(5.2);
        let off = -(outer * 0.22);
        (outer, inner, off)
    };
    let rim_border = if dark { 0xFFFFFF24 } else { 0x0000001A };
    let badge_ring_bg = if dark { 0x26282E } else { 0xFFFFFF };
    let badge_ring_border = if dark { 0xFFFFFF22 } else { 0x00000018 };

    let mut tile = div()
        .relative()
        .w(px(tile_px))
        .h(px(tile_px))
        .rounded(px(radius))
        .bg(rgb(bg))
        .border_1()
        .border_color(rgba(rim_border))
        .shadow(vec![
            gpui::BoxShadow {
                color: rgba(if dark { 0x00000050 } else { 0x0000001E }).into(),
                offset: gpui::point(px(0.0), px(1.5)),
                blur_radius: px(4.5),
                spread_radius: px(-0.5),
                inset: false,
            },
            gpui::BoxShadow {
                color: rgba(if dark { 0x00000038 } else { 0x00000012 }).into(),
                offset: gpui::point(px(0.0), px(0.5)),
                blur_radius: px(1.5),
                spread_radius: px(0.0),
                inset: false,
            },
        ])
        .flex()
        .items_center()
        .justify_center()
        .flex_shrink_0();
    if let Some(ri) = cached_glyph_image(spec, fg, glyph_px) {
        tile = tile.child(img(ri).w(px(glyph_px)).h(px(glyph_px)));
    }
    if let Some(dot_rgb) = status_badge_rgb {
        tile = tile.child(
            div()
                .absolute()
                .top(px(badge_offset))
                .right(px(badge_offset))
                .w(px(badge_outer))
                .h(px(badge_outer))
                .rounded(px(999.0))
                .bg(rgb(badge_ring_bg))
                .border_1()
                .border_color(rgba(badge_ring_border))
                .shadow_xs()
                .flex()
                .items_center()
                .justify_center()
                .child(
                    div()
                        .w(px(badge_inner))
                        .h(px(badge_inner))
                        .rounded(px(999.0))
                        .bg(rgb(dot_rgb)),
                ),
        );
    }
    tile
}

/// Resolve a luminous brand accent RGB color for a program's `working` orbital light-tail.
/// Colored agents/tools match their official icon card color (gently lifted on dark themes for
/// crisp contrast); monochrome black/white/gray icons fall back to `fallback_rgb`.
pub fn program_accent_color(program: &str, dark: bool, fallback_rgb: u32) -> u32 {
    let Some(name) = resolve_glyph_name(program) else {
        return fallback_rgb;
    };
    let explicit = match name {
        "claude" => Some(0xD97757),
        "antigravity" => Some(0x3888F8),
        "gemini" => Some(0x9A7CF6),
        "hermes" => Some(0x7460FF),
        "amp" => Some(0xF04838),
        "crush" => Some(0x7B61FF),
        "devin" => Some(0x20C098),
        "kiro" => Some(0x9850FF),
        "mistral" => Some(0xFA520F),
        "openclaw" => Some(0xE04444),
        "leaf" => Some(0x26C485),
        "ssh" => Some(0x14B8A6),
        "android" => Some(0x3DDC84),
        "tmux" => Some(0x1BB91F),
        "herdr" => Some(0xEA7B3C),
        "zellij" => Some(0x7DA6C7),
        _ => None,
    };
    if let Some(c) = explicit {
        return c;
    }
    let Some(spec) = lookup_spec(name) else {
        return fallback_rgb;
    };
    let Some(bg) = spec.card_bg else {
        return fallback_rgb;
    };
    let r = ((bg >> 16) & 0xFF) as f32;
    let g = ((bg >> 8) & 0xFF) as f32;
    let b = (bg & 0xFF) as f32;
    let max_c = r.max(g).max(b);
    let min_c = r.min(g).min(b);
    let chroma = max_c - min_c;
    // Skip monochrome/near-black/near-white tiles (e.g. OpenCode, Codex, Pi, Cursor, terminal)
    if chroma < 38.0 || max_c < 60.0 {
        return fallback_rgb;
    }
    // Gently brighten darker saturated colors on dark backgrounds so the comet glows crisply.
    if dark && (0.299 * r + 0.587 * g + 0.114 * b) < 110.0 {
        let lift = |v: f32| -> u32 { (v + (255.0 - v) * 0.28).round().clamp(0.0, 255.0) as u32 };
        return (lift(r) << 16) | (lift(g) << 8) | lift(b);
    }
    bg
}

/// Return true if a resolved Rex glyph name represents an AI coding agent.
pub fn is_agent_glyph(glyph: &str) -> bool {
    matches!(
        glyph,
        "claude"
            | "codex"
            | "opencode"
            | "antigravity"
            | "gemini"
            | "amp"
            | "cursor"
            | "copilot"
            | "crush"
            | "devin"
            | "droid"
            | "grok"
            | "hermes"
            | "kiro"
            | "mastra"
            | "mistral"
            | "openclaw"
            | "poolside-icon"
            | "prime-agent"
            | "pi"
    )
}

/// Return true if a resolved Rex glyph name represents an interactive shell environment.
pub fn is_shell_glyph(glyph: &str) -> bool {
    matches!(
        glyph,
        "terminal" | "zsh" | "bash" | "fish" | "nushell" | "pwsh" | "cmd"
    )
}

fn program_priority(glyph: Option<&'static str>) -> u8 {
    match glyph {
        Some(g) if is_agent_glyph(g) => 0,
        Some(g) if is_shell_glyph(g) => 2,
        None => 2,
        Some(_) => 1,
    }
}

/// Render a landscape (wide, heavily rounded) Rex card icon tailored for compact vertical
/// stacking in the sidebar session list (matching Rex's flat pill-rectangle cards).
pub fn rex_session_card_icon(
    program: &str,
    w_px: f32,
    h_px: f32,
    plain_tile_bg: u32,
    plain_tile_fg: u32,
) -> impl IntoElement {
    let scale = render_scale_factor();
    let resolved = resolve_glyph_name(program);
    let terminal_spec = lookup_spec("terminal").unwrap();
    let (spec, bg, fg) = match resolved.and_then(lookup_spec) {
        Some(s) => (
            s,
            s.card_bg.unwrap_or(plain_tile_bg),
            s.card_fg.unwrap_or(plain_tile_fg),
        ),
        None => (terminal_spec, plain_tile_bg, plain_tile_fg),
    };
    let card_w = if scale < 1.5 { w_px.round() } else { w_px };
    let card_h = if scale < 1.5 { h_px.round() } else { h_px };
    let glyph_px = snap_glyph_px(card_h, 0.72, scale);
    let radius = (card_h * 0.34).max(3.8);
    let mut tile = div()
        .w(px(card_w))
        .h(px(card_h))
        .rounded(px(radius))
        .bg(rgb(bg))
        .flex()
        .items_center()
        .justify_center()
        .flex_shrink_0();
    if let Some(ri) = cached_glyph_image(spec, fg, glyph_px) {
        tile = tile.child(img(ri).w(px(glyph_px)).h(px(glyph_px)));
    }
    tile
}

/// Candidate pane entry for activity-ordered sidebar session icon stacking.
#[derive(Clone, Debug)]
pub struct SessionIconCandidate {
    pub program: String,
    /// Primary activity rank: 5 = blocked (waiting), 4 = error, 3 = working, 2 = unseen, 1 = done/idle status, 0 = none.
    pub status_priority: u8,
    /// Most recent activity timestamp (epoch ms).
    pub last_activity_ms: u64,
    /// True if this pane is the focused/active pane in the session.
    pub is_active: bool,
}

/// Select up to `max_count` session icons ordered with the **most active pane in front** (`idx 0`):
/// 1. Live urgent/unread status (`blocked` > `error` > `working` > `unseen`)
/// 2. Program category (AI Agent > Tool/Editor > Shell), so a background shell activity event
///    never pushes an AI agent (e.g. Hermes, Claude, OpenCode) behind a plain shell
/// 3. Currently focused/active pane in the session (`is_active`)
/// 4. Most recent activity timestamp (`last_activity_ms` descending)
/// 5. Calm OSC status tie-breaker (`done`/`idle` > none)
/// Distinct program icons appear first; remaining slots up to `min(candidates.len(), max_count)`
/// are filled from extra panes in activity order so multi-pane sessions visibly stack up to 3.
pub fn select_session_stack_by_activity(
    candidates: &[SessionIconCandidate],
    max_count: usize,
) -> Vec<String> {
    if max_count == 0 {
        return Vec::new();
    }
    let mut ranked: Vec<(usize, u8, u8, bool, u64, u8, Option<&'static str>, &str)> = candidates
        .iter()
        .enumerate()
        .map(|(orig_idx, c)| {
            let key = resolve_glyph_name(&c.program);
            // Invert `program_priority` (0=agent, 1=tool, 2=shell) into descending tier (2=agent, 1=tool, 0=shell)
            let prog_tier = 2u8.saturating_sub(program_priority(key));
            // Only live/urgent states (`blocked`=5, `error`=4, `working`=3, `unseen`=2) override program tier.
            let urgent_rank = if c.status_priority >= 2 { c.status_priority } else { 0 };
            let calm_status = u8::from(c.status_priority == 1);
            (
                orig_idx,
                urgent_rank,
                prog_tier,
                c.is_active,
                c.last_activity_ms,
                calm_status,
                key,
                c.program.as_str(),
            )
        })
        .collect();

    ranked.sort_by(|a, b| {
        b.1.cmp(&a.1)
            .then_with(|| b.2.cmp(&a.2))
            .then_with(|| b.3.cmp(&a.3))
            .then_with(|| b.4.cmp(&a.4))
            .then_with(|| b.5.cmp(&a.5))
            .then_with(|| a.0.cmp(&b.0))
    });

    let mut picked: Vec<String> = Vec::with_capacity(max_count);
    let mut seen_keys: Vec<Option<&'static str>> = Vec::with_capacity(max_count);
    let mut leftovers: Vec<String> = Vec::new();

    for (_, _, _, _, _, _, key, prog) in ranked {
        if !seen_keys.contains(&key) {
            seen_keys.push(key);
            if picked.len() < max_count {
                picked.push(prog.to_string());
            }
        } else {
            leftovers.push(prog.to_string());
        }
    }
    for prog in leftovers {
        if picked.len() >= max_count {
            break;
        }
        picked.push(prog);
    }
    if picked.is_empty() {
        picked.push(String::new());
    }
    picked
}

/// Select up to `max_count` session icons, prioritizing distinct AI coding agents first,
/// then distinct tools/editors, then shells, and finally filling any remaining slots up to
/// `min(programs.len(), max_count)` from extra panes so multi-pane sessions visibly stack up to 3.
#[allow(dead_code)]
pub fn select_session_stack_programs(programs: &[String], max_count: usize) -> Vec<String> {
    if max_count == 0 {
        return Vec::new();
    }
    let mut distinct: Vec<(u8, String)> = Vec::new();
    let mut seen_keys: Vec<Option<&'static str>> = Vec::new();
    let mut leftovers: Vec<(u8, String)> = Vec::new();
    for p in programs {
        let key = resolve_glyph_name(p);
        let prio = program_priority(key);
        if !seen_keys.contains(&key) {
            seen_keys.push(key);
            distinct.push((prio, p.clone()));
        } else {
            leftovers.push((prio, p.clone()));
        }
    }
    // Stable sort keeps original order within the same priority tier.
    distinct.sort_by_key(|(prio, _)| *prio);
    leftovers.sort_by_key(|(prio, _)| *prio);

    let mut picked: Vec<String> = distinct
        .into_iter()
        .take(max_count)
        .map(|(_, p)| p)
        .collect();
    for (_, p) in leftovers {
        if picked.len() >= max_count {
            break;
        }
        picked.push(p);
    }
    if picked.is_empty() {
        picked.push(String::new());
    }
    picked
}

/// Status dot badge overlaid at the top-right corner of a Rex session or tab icon.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IconStatusKind {
    Blocked,
    Error,
    Unseen,
    Done,
}

/// Resolve the Rex-style icon-corner status badge from aggregated pane status & unseen state.
/// Priority: `blocked` (amber) > `error` (red) > `unseen` (blue) > `done` (green).
/// Actively `working` panes without higher-priority/unseen alerts leave the icon corner clean
/// while displaying the pulsing `···` indicator on the right.
pub fn resolve_icon_status_kind(top_state: Option<&str>, has_unseen: bool) -> Option<IconStatusKind> {
    match top_state {
        Some("blocked") => Some(IconStatusKind::Blocked),
        Some("error") => Some(IconStatusKind::Error),
        _ if has_unseen => Some(IconStatusKind::Unseen),
        Some("working") => None,
        Some("done") => Some(IconStatusKind::Done),
        _ => None,
    }
}

/// Render Rex-style compact vertical perspective card-deck stack (up to 3, most-active in front)
/// using flat landscape rounded-rectangle cards (width > height) with Rex's signature outer
/// bezel frame, hairline border, soft drop shadow, and optional top-right status badge dot.
pub fn rex_vertical_stacked_icons(
    candidates: &[SessionIconCandidate],
    slot_w: f32,
    dark: bool,
    plain_tile_bg: u32,
    plain_tile_fg: u32,
    status_badge_rgb: Option<u32>,
) -> impl IntoElement {
    const MAX_VERTICAL_STACK: usize = 3;
    let picked = select_session_stack_by_activity(candidates, MAX_VERTICAL_STACK);
    let scale = render_scale_factor();
    let low_dpi = scale < 1.5;
    // Rex card bezel: crisp white frame + soft hairline border on light theme, subtle elevated rim on dark.
    let bezel_bg = if dark { 0x353840 } else { 0xFFFFFF };
    let bezel_border = if dark { 0xFFFFFF24 } else { 0x00000022 };
    let badge_outer = 10.0f32;
    let badge_inner = if low_dpi { 6.0f32 } else { 6.8f32 };

    if picked.len() == 1 {
        let (card_w, card_h, pad) = if low_dpi {
            let cw = ((slot_w - 4.0).clamp(18.0, 24.0) / 2.0).round() * 2.0;
            let ch = ((cw * 0.75) / 2.0).round() * 2.0;
            (cw, ch, 1.0f32)
        } else {
            let cw = (slot_w - 3.5).clamp(19.0, 24.5);
            let ch = (cw * 0.72).round();
            (cw, ch, 0.65f32)
        };
        let border = 1.0f32;
        let outer_w = card_w + (pad + border) * 2.0;
        let outer_h = card_h + (pad + border) * 2.0;
        let outer_r = (card_h * 0.34 + pad + border).max(4.8);
        let front_left = ((slot_w - outer_w) * 0.5).max(0.0);
        let mut wrap = div()
            .relative()
            .w(px(slot_w))
            .h(px(outer_h))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .child(
                div()
                    .w(px(outer_w))
                    .h(px(outer_h))
                    .rounded(px(outer_r))
                    .bg(rgb(bezel_bg))
                    .border_1()
                    .border_color(rgba(bezel_border))
                    .shadow_xs()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(rex_session_card_icon(
                        &picked[0],
                        card_w,
                        card_h,
                        plain_tile_bg,
                        plain_tile_fg,
                    )),
            );
        if let Some(dot_rgb) = status_badge_rgb {
            let badge_top = if low_dpi { -2.0 } else { -2.5 };
            let badge_left = if low_dpi {
                (front_left + outer_w - 8.0).round()
            } else {
                front_left + outer_w - 7.5
            };
            wrap = wrap.child(
                div()
                    .absolute()
                    .top(px(badge_top))
                    .left(px(badge_left))
                    .w(px(badge_outer))
                    .h(px(badge_outer))
                    .rounded(px(999.0))
                    .bg(rgb(bezel_bg))
                    .shadow_xs()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        div()
                            .w(px(badge_inner))
                            .h(px(badge_inner))
                            .rounded(px(999.0))
                            .bg(rgb(dot_rgb)),
                    ),
            );
        }
        return wrap;
    }

    let count = picked.len();
    let border = 1.0f32;
    let (pad, step_y, front_w, front_h, taper_w, taper_h) = if low_dpi {
        let fw = ((slot_w - 4.0).clamp(18.0, 24.0) / 2.0).round() * 2.0;
        (1.0f32, 4.0f32, fw, 16.0f32, 2.0f32, 2.0f32)
    } else {
        let pad = 0.6f32;
        let step_y = if count == 2 { 4.2f32 } else { 3.8f32 };
        let fw = (slot_w - (pad + border) * 2.0 - 0.5).clamp(19.0, 24.5);
        let fh = if count == 2 { 17.0f32 } else { 16.0f32 };
        (pad, step_y, fw, fh, 2.6f32, 1.4f32)
    };
    let front_outer_w = front_w + (pad + border) * 2.0;
    let front_outer_h = front_h + (pad + border) * 2.0;
    let front_top = (count - 1) as f32 * step_y;
    let front_left = ((slot_w - front_outer_w) * 0.5).max(0.0);
    let total_h = (front_outer_h + front_top).ceil();

    // Draw back-to-front: idx = count-1 (topmost back card) down to idx = 0 (bottom front agent card).
    let mut stack = div()
        .relative()
        .w(px(slot_w))
        .h(px(total_h))
        .flex_shrink_0();
    for idx in (0..count).rev() {
        let card_w = (front_w - idx as f32 * taper_w).max(12.0);
        let card_h = (front_h - idx as f32 * taper_h).max(10.0);
        let outer_w = card_w + (pad + border) * 2.0;
        let outer_h = card_h + (pad + border) * 2.0;
        let top = (count - 1 - idx) as f32 * step_y;
        let left = if low_dpi {
            ((slot_w - outer_w) * 0.5).round().max(0.0)
        } else {
            ((slot_w - outer_w) * 0.5).max(0.0)
        };
        let radius = (card_h * 0.34 + pad + border).max(4.8);
        stack = stack.child(
            div()
                .absolute()
                .top(px(top))
                .left(px(left))
                .w(px(outer_w))
                .h(px(outer_h))
                .rounded(px(radius))
                .bg(rgb(bezel_bg))
                .border_1()
                .border_color(rgba(bezel_border))
                .shadow_xs()
                .flex()
                .items_center()
                .justify_center()
                .child(rex_session_card_icon(
                    &picked[idx],
                    card_w,
                    card_h,
                    plain_tile_bg,
                    plain_tile_fg,
                )),
        );
    }
    if let Some(dot_rgb) = status_badge_rgb {
        stack = stack.child(
            div()
                .absolute()
                .top(px((front_top - 3.5).max(0.0)))
                .left(px(front_left + front_outer_w - 7.5))
                .w(px(badge_outer))
                .h(px(badge_outer))
                .rounded(px(999.0))
                .bg(rgb(bezel_bg))
                .shadow_xs()
                .flex()
                .items_center()
                .justify_center()
                .child(
                    div()
                        .w(px(badge_inner))
                        .h(px(badge_inner))
                        .rounded(px(999.0))
                        .bg(rgb(dot_rgb)),
                ),
        );
    }
    stack
}

/// Render stacked Rex icons for a tab (or session) containing multiple panes.
/// Shows up to 4 overlapping rounded-square brand cards separated by a crisp ring,
/// with an optional Rex-style top-right status badge dot on the frontmost card.
/// When `fill_duplicates` is true (e.g. for multi-pane tabs), 2–4 panes running the same
/// program still render 2–4 stacked cards so the stack visibly reflects pane count.
pub fn rex_stacked_icons(
    programs: &[String],
    size_px: f32,
    ring_bg: u32,
    plain_tile_bg: u32,
    plain_tile_fg: u32,
    fill_duplicates: bool,
    status_badge_rgb: Option<u32>,
) -> impl IntoElement {
    const MAX_STACK: usize = 4;
    // Preserve order of panes (primary/focused first); prefer distinct icons up to 4
    let mut picked: Vec<String> = Vec::new();
    let mut seen_keys: Vec<Option<&'static str>> = Vec::new();
    let mut leftovers: Vec<String> = Vec::new();
    for p in programs {
        let key = resolve_glyph_name(p);
        if !seen_keys.contains(&key) {
            seen_keys.push(key);
            picked.push(p.clone());
            if picked.len() == MAX_STACK {
                break;
            }
        } else {
            leftovers.push(p.clone());
        }
    }
    if fill_duplicates {
        for p in leftovers {
            if picked.len() >= MAX_STACK {
                break;
            }
            picked.push(p);
        }
    }
    if picked.is_empty() {
        picked.push(String::new());
    }

    let scale = render_scale_factor();
    let low_dpi = scale < 1.5;
    let tile_px = if low_dpi { size_px.round() } else { size_px };
    let badge_outer = if low_dpi { 8.0f32 } else { 8.5f32 };
    let badge_inner = if low_dpi { 6.0f32 } else { 5.5f32 };

    if picked.len() == 1 {
        let mut single = div()
            .relative()
            .w(px(tile_px))
            .h(px(tile_px))
            .flex_shrink_0()
            .child(rex_program_icon(&picked[0], tile_px, plain_tile_bg, plain_tile_fg));
        if let Some(dot_rgb) = status_badge_rgb {
            let badge_off = if low_dpi { -2.0 } else { -2.5 };
            single = single.child(
                div()
                    .absolute()
                    .top(px(badge_off))
                    .right(px(badge_off))
                    .w(px(badge_outer))
                    .h(px(badge_outer))
                    .rounded(px(999.0))
                    .bg(rgb(ring_bg))
                    .shadow_xs()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        div()
                            .w(px(badge_inner))
                            .h(px(badge_inner))
                            .rounded(px(999.0))
                            .bg(rgb(dot_rgb)),
                    ),
            );
        }
        return single;
    }

    let step = (tile_px * 0.34).round().max(5.0);
    let ring = if low_dpi { 1.0f32 } else { 0.75f32 };
    let outer = tile_px + ring * 2.0;
    let total_w = outer + step * (picked.len() - 1) as f32;
    let radius = (tile_px * 0.27 + ring).max(4.0);

    // Draw back-to-front so the primary (leftmost) icon sits cleanly on top
    let mut stack = div()
        .relative()
        .w(px(total_w))
        .h(px(outer))
        .flex_shrink_0();
    for idx in (0..picked.len()).rev() {
        let left = idx as f32 * step;
        stack = stack.child(
            div()
                .absolute()
                .top(px(0.0))
                .left(px(left))
                .w(px(outer))
                .h(px(outer))
                .rounded(px(radius))
                .bg(rgb(ring_bg))
                .flex()
                .items_center()
                .justify_center()
                .child(rex_program_icon(&picked[idx], tile_px, plain_tile_bg, plain_tile_fg)),
        );
    }
    if let Some(dot_rgb) = status_badge_rgb {
        stack = stack.child(
            div()
                .absolute()
                .top(px(-2.0))
                .left(px(outer - 6.0))
                .w(px(badge_outer))
                .h(px(badge_outer))
                .rounded(px(999.0))
                .bg(rgb(ring_bg))
                .shadow_xs()
                .flex()
                .items_center()
                .justify_center()
                .child(
                    div()
                        .w(px(badge_inner))
                        .h(px(badge_inner))
                        .rounded(px(999.0))
                        .bg(rgb(dot_rgb)),
                ),
        );
    }
    stack
}

const RETTY_DINO_PNG: &[u8] = include_bytes!("../../assets/retty_dino.png");

fn cached_retty_dino_image(logical_px: f32) -> Option<Arc<RenderImage>> {
    static CACHE: OnceLock<Mutex<HashMap<u32, Arc<RenderImage>>>> = OnceLock::new();
    let target_px = target_phys_px(logical_px, render_scale_factor());
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(map) = cache.lock() {
        if let Some(hit) = map.get(&target_px) {
            return Some(hit.clone());
        }
    }
    let decoded = image::load_from_memory_with_format(RETTY_DINO_PNG, image::ImageFormat::Png)
        .ok()?
        .to_rgba8();
    let buf = resize_colored_to_bgra(&decoded, target_px)?;
    let ri = Arc::new(RenderImage::new(SmallVec::from_elem(
        image::Frame::new(buf),
        1,
    )));
    if let Ok(mut map) = cache.lock() {
        map.insert(target_px, ri.clone());
    }
    Some(ri)
}

/// Render Retty's standalone transparent triceratops head mark (no background tile),
/// displayed to the left of the sidebar toggle button on Windows and Linux.
pub fn retty_dino_icon(size_px: f32) -> impl IntoElement {
    let scale = render_scale_factor();
    let snapped = if scale < 1.5 { size_px.round() } else { size_px };
    let mut wrap = div()
        .w(px(snapped))
        .h(px(snapped))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center();
    if let Some(ri) = cached_retty_dino_image(snapped) {
        wrap = wrap.child(img(ri).w(px(snapped)).h(px(snapped)));
    }
    wrap
}

fn cached_app_icon_image(
    style: crate::config::AppIconStyle,
    logical_px: f32,
) -> Option<Arc<RenderImage>> {
    static CACHE: OnceLock<Mutex<HashMap<(crate::config::AppIconStyle, u32), Arc<RenderImage>>>> =
        OnceLock::new();
    let target_px = target_phys_px(logical_px, render_scale_factor());
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(map) = cache.lock() {
        if let Some(hit) = map.get(&(style, target_px)) {
            return Some(hit.clone());
        }
    }
    let png = crate::app_icon::icon_png_bytes(style);
    let decoded = image::load_from_memory_with_format(png, image::ImageFormat::Png)
        .ok()?
        .to_rgba8();
    let buf = resize_colored_to_bgra(&decoded, target_px)?;
    let ri = Arc::new(RenderImage::new(SmallVec::from_elem(
        image::Frame::new(buf),
        1,
    )));
    if let Ok(mut map) = cache.lock() {
        map.insert((style, target_px), ri.clone());
    }
    Some(ri)
}

/// Render a high-DPI preview of one of Retty's selectable application icons for Settings.
pub fn app_icon_preview(style: crate::config::AppIconStyle, size_px: f32) -> impl IntoElement {
    let scale = render_scale_factor();
    let snapped = if scale < 1.5 { size_px.round() } else { size_px };
    let mut wrap = div()
        .w(px(snapped))
        .h(px(snapped))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center();
    if let Some(ri) = cached_app_icon_image(style, snapped) {
        wrap = wrap.child(img(ri).w(px(snapped)).h(px(snapped)));
    }
    wrap
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_and_decodes_major_agent_and_process_glyphs() {
        set_render_scale_factor(1.0);
        assert!(cached_retty_dino_image(20.0).is_some());
        set_render_scale_factor(2.0);
        assert!(cached_retty_dino_image(20.0).is_some());
        for style in crate::config::AppIconStyle::ALL {
            assert!(
                cached_app_icon_image(*style, 56.0).is_some(),
                "app icon preview failed to decode for {:?}",
                style
            );
        }
        assert_eq!(snap_glyph_px(24.0, 0.64, 1.0), 16.0);
        assert_eq!(snap_glyph_px(20.0, 0.64, 1.0), 14.0);
        assert_eq!(snap_glyph_px(19.0, 0.68, 1.0), 13.0);
        assert_eq!(snap_glyph_px(18.0, 0.72, 1.0), 14.0);
        assert_eq!(snap_glyph_px(16.0, 0.72, 1.0), 12.0);
        assert_eq!(target_phys_px(13.0, 1.0), 13);
        assert_eq!(target_phys_px(13.0, 2.0), 26);
        assert_eq!(target_phys_px(16.0, 1.5), 24);
        assert_eq!(program_accent_color("claude", true, 0x3B82F6), 0xD97757);
        assert_eq!(program_accent_color("antigravity", false, 0x3B82F6), 0x3888F8);
        assert_eq!(program_accent_color("hermes", true, 0x3B82F6), 0x7460FF);
        assert_eq!(program_accent_color("opencode", true, 0x3B82F6), 0x3B82F6);
        assert_eq!(program_accent_color("omp", false, 0x3B82F6), 0x3B82F6);
        assert_eq!(resolve_glyph_name("claude-code"), Some("claude"));
        assert_eq!(resolve_glyph_name("antigravity"), Some("antigravity"));
        assert_eq!(resolve_glyph_name("opencode"), Some("opencode"));
        assert_eq!(resolve_glyph_name("codex"), Some("codex"));
        assert_eq!(resolve_glyph_name("gemini"), Some("gemini"));
        assert_eq!(resolve_glyph_name("omp"), Some("pi"));
        assert_eq!(resolve_glyph_name("oh-my-pi"), Some("pi"));
        assert_eq!(resolve_glyph_name("pi-coding-agent"), Some("pi"));
        assert_eq!(resolve_glyph_name("amp-cli"), Some("amp"));
        assert_eq!(resolve_glyph_name("cursor-agent"), Some("cursor"));
        assert_eq!(resolve_glyph_name("copilot-cli"), Some("copilot"));
        assert_eq!(resolve_glyph_name("crush"), Some("crush"));
        assert_eq!(resolve_glyph_name("devin-cli"), Some("devin"));
        assert_eq!(resolve_glyph_name("factory-droid"), Some("droid"));
        assert_eq!(resolve_glyph_name("grok-cli"), Some("grok"));
        assert_eq!(resolve_glyph_name("kiro-cli"), Some("kiro"));
        assert_eq!(resolve_glyph_name("vibe"), Some("mistral"));
        assert_eq!(resolve_glyph_name("poolside"), Some("poolside-icon"));
        assert_eq!(resolve_glyph_name("mastra"), Some("mastra"));
        assert_eq!(resolve_glyph_name("prime-agent"), Some("prime-agent"));
        assert_eq!(resolve_glyph_name("hermes"), Some("hermes"));
        assert!(is_agent_glyph("pi"));
        assert!(is_agent_glyph("mistral"));
        assert!(is_agent_glyph("poolside-icon"));
        assert!(is_agent_glyph("mastra"));
        assert_eq!(resolve_glyph_name("nvim"), Some("neovim"));
        assert_eq!(resolve_glyph_name("cargo"), Some("cargo"));
        assert_eq!(resolve_glyph_name("cargo.exe"), Some("cargo"));
        assert_eq!(resolve_glyph_name("cargo-clippy"), Some("cargo"));
        assert_eq!(resolve_glyph_name("rustc"), Some("rust"));
        assert_eq!(resolve_glyph_name("rustc.exe"), Some("rust"));
        assert_eq!(resolve_glyph_name("rustup"), Some("rust"));
        assert_eq!(resolve_glyph_name("rust-analyzer"), Some("rust"));
        assert_eq!(resolve_glyph_name("leaf"), Some("leaf"));
        assert_eq!(resolve_glyph_name("leaf.exe"), Some("leaf"));
        assert_eq!(resolve_glyph_name("leaf-1.21.4"), Some("leaf"));
        assert_eq!(resolve_glyph_name("leafmc"), Some("leaf"));
        assert_eq!(resolve_glyph_name("ssh"), Some("ssh"));
        assert_eq!(resolve_glyph_name("ssh.exe"), Some("ssh"));
        assert_eq!(resolve_glyph_name("/usr/bin/ssh"), Some("ssh"));
        assert_eq!(resolve_glyph_name("autossh"), Some("ssh"));
        assert_eq!(resolve_glyph_name("mosh-client"), Some("ssh"));
        assert_eq!(resolve_glyph_name("sftp"), Some("ssh"));
        assert_eq!(resolve_glyph_name("scp"), Some("ssh"));
        assert_eq!(resolve_glyph_name("adb"), Some("android"));
        assert_eq!(resolve_glyph_name("adb.exe"), Some("android"));
        assert_eq!(
            resolve_glyph_name("/Users/dev/Library/Android/sdk/platform-tools/adb"),
            Some("android")
        );
        assert_eq!(resolve_glyph_name("adb-sync"), Some("android"));
        assert_eq!(resolve_glyph_name("fastboot"), Some("android"));
        assert_eq!(resolve_glyph_name("scrcpy"), Some("android"));
        assert_eq!(resolve_glyph_name("android"), Some("android"));
        assert_eq!(program_accent_color("adb", true, 0x3B82F6), 0x3DDC84);
        assert_eq!(resolve_glyph_name("tmux"), Some("tmux"));
        assert_eq!(resolve_glyph_name("/opt/homebrew/bin/tmux"), Some("tmux"));
        assert_eq!(resolve_glyph_name("tmuxp"), Some("tmux"));
        assert_eq!(program_accent_color("tmux", true, 0x3B82F6), 0x1BB91F);
        assert_eq!(resolve_glyph_name("herdr"), Some("herdr"));
        assert_eq!(resolve_glyph_name("herdr-core"), Some("herdr"));
        assert_eq!(resolve_glyph_name("sheprd"), Some("herdr"));
        assert_eq!(program_accent_color("herdr", true, 0x3B82F6), 0xEA7B3C);
        assert_eq!(resolve_glyph_name("zellij"), Some("zellij"));
        assert_eq!(resolve_glyph_name("zellij-server"), Some("zellij"));
        assert_eq!(program_accent_color("zellij", true, 0x3B82F6), 0x7DA6C7);
        assert_eq!(resolve_glyph_name("hermes"), Some("hermes"));
        assert_eq!(resolve_glyph_name("hermes-agent"), Some("hermes"));
        assert_eq!(resolve_glyph_name("agy"), Some("antigravity"));
        assert_eq!(resolve_glyph_name("gemini-cli"), Some("gemini"));
        assert_eq!(resolve_glyph_name("jupyter-lab"), Some("jupyter"));
        assert!(is_agent_glyph("hermes"));
        assert_eq!(resolve_glyph_name("zsh"), Some("zsh"));
        assert_eq!(resolve_glyph_name("-zsh"), Some("zsh"));
        assert_eq!(resolve_glyph_name("bash"), Some("bash"));
        assert_eq!(resolve_glyph_name("git-bash.exe"), Some("bash"));
        assert_eq!(resolve_glyph_name("fish"), Some("fish"));
        assert_eq!(resolve_glyph_name("nu"), Some("nushell"));
        assert_eq!(resolve_glyph_name("nushell"), Some("nushell"));
        assert_eq!(resolve_glyph_name("pwsh"), Some("pwsh"));
        assert_eq!(resolve_glyph_name("pwsh.exe"), Some("pwsh"));
        assert_eq!(resolve_glyph_name("\"C:\\Program Files\\PowerShell\\7\\pwsh.exe\""), Some("pwsh"));
        assert_eq!(resolve_glyph_name("powershell.exe"), Some("pwsh"));
        assert_eq!(resolve_glyph_name("cmd"), Some("cmd"));
        assert_eq!(resolve_glyph_name("cmd.exe"), Some("cmd"));
        assert_eq!(resolve_glyph_name("sh"), Some("terminal"));
        assert!(is_shell_glyph("pwsh"));
        assert!(is_shell_glyph("cmd"));
        assert!(is_shell_glyph("bash"));
        assert!(is_shell_glyph("zsh"));
        assert_eq!(resolve_glyph_name("unknown-tool-xyz"), None);
        for name in ["claude", "antigravity", "opencode", "codex", "gemini", "hermes", "neovim", "node", "python", "cargo", "rust", "leaf", "ssh", "android", "tmux", "herdr", "zellij", "bash", "zsh", "fish", "nushell", "pwsh", "cmd", "terminal", "btop", "docker"] {
            let spec = lookup_spec(name).expect(name);
            for phys_px in [13u32, 26u32] {
                let ri = cached_glyph_image_at_size(spec, spec.card_fg.unwrap_or(0xFFFFFF), phys_px)
                    .unwrap_or_else(|| panic!("failed to decode {name} at {phys_px}px"));
                assert_eq!(ri.size(0), gpui::size(gpui::DevicePixels(phys_px as i32), gpui::DevicePixels(phys_px as i32)));
            }
        }
    }

    #[test]
    fn session_stack_prioritizes_agents_deduplicates_and_caps_at_three() {
        let input: Vec<String> = vec![
            "zsh".into(),
            "zsh".into(),
            "neovim".into(),
            "claude".into(),
            "opencode".into(),
            "codex".into(),
            "antigravity".into(),
        ];
        let picked = select_session_stack_programs(&input, 3);
        assert_eq!(picked, vec!["claude", "opencode", "codex"]);

        let mixed: Vec<String> = vec!["bash".into(), "neovim".into(), "gemini".into()];
        let picked2 = select_session_stack_programs(&mixed, 3);
        assert_eq!(picked2, vec!["gemini", "neovim", "bash"]);

        let win_shells: Vec<String> = vec!["pwsh.exe".into(), "cmd.exe".into(), "cargo".into(), "claude".into()];
        assert_eq!(select_session_stack_programs(&win_shells, 3), vec!["claude", "cargo", "pwsh.exe"]);

        // Sessions with 3 panes where 2 are shells still show 3 stacked cards (agent in front + 2 shells behind)
        let dup_shells: Vec<String> = vec!["zsh".into(), "zsh".into(), "claude".into()];
        assert_eq!(select_session_stack_programs(&dup_shells, 3), vec!["claude", "zsh", "zsh"]);

        let empty: Vec<String> = Vec::new();
        assert_eq!(select_session_stack_programs(&empty, 3), vec![""]);
    }

    #[test]
    fn session_stack_orders_most_active_in_front() {
        let candidates = vec![
            SessionIconCandidate {
                program: "antigravity".into(),
                status_priority: 2, // done, older
                last_activity_ms: 1000,
                is_active: false,
            },
            SessionIconCandidate {
                program: "opencode".into(),
                status_priority: 3, // working!
                last_activity_ms: 5000,
                is_active: false,
            },
            SessionIconCandidate {
                program: "claude".into(),
                status_priority: 5, // blocked / waiting -> most urgent!
                last_activity_ms: 4000,
                is_active: false,
            },
            SessionIconCandidate {
                program: "zsh".into(),
                status_priority: 0,
                last_activity_ms: 6000,
                is_active: true,
            },
        ];
        // blocked (claude) > working (opencode) > done (antigravity)
        assert_eq!(
            select_session_stack_by_activity(&candidates, 3),
            vec!["claude", "opencode", "antigravity"]
        );

        // Calm AI agents stay ahead of tools/shells even if a shell had more recent pwd/process chatter;
        // within the same program tier, focused/more recently active comes first!
        let plain = vec![
            SessionIconCandidate {
                program: "claude".into(),
                status_priority: 0,
                last_activity_ms: 100,
                is_active: false,
            },
            SessionIconCandidate {
                program: "hermes".into(),
                status_priority: 0,
                last_activity_ms: 900,
                is_active: true,
            },
            SessionIconCandidate {
                program: "leaf".into(),
                status_priority: 0,
                last_activity_ms: 500,
                is_active: false,
            },
        ];
        assert_eq!(
            select_session_stack_by_activity(&plain, 3),
            vec!["hermes", "claude", "leaf"]
        );

        // Exact regression: hermes (already running before Retty started, last_activity_ms=0)
        // stays in front of a newly split/active zsh shell!
        let hermes_and_shell = vec![
            SessionIconCandidate {
                program: "hermes".into(),
                status_priority: 0,
                last_activity_ms: 0,
                is_active: true,
            },
            SessionIconCandidate {
                program: "zsh".into(),
                status_priority: 0,
                last_activity_ms: 99_999,
                is_active: false,
            },
        ];
        assert_eq!(
            select_session_stack_by_activity(&hermes_and_shell, 3),
            vec!["hermes", "zsh"]
        );
    }

    #[test]
    fn resolves_rex_icon_corner_status_badge_priority() {
        assert_eq!(resolve_icon_status_kind(Some("blocked"), false), Some(IconStatusKind::Blocked));
        assert_eq!(resolve_icon_status_kind(Some("blocked"), true), Some(IconStatusKind::Blocked));
        assert_eq!(resolve_icon_status_kind(Some("error"), true), Some(IconStatusKind::Error));
        assert_eq!(resolve_icon_status_kind(Some("done"), true), Some(IconStatusKind::Unseen));
        assert_eq!(resolve_icon_status_kind(Some("working"), true), Some(IconStatusKind::Unseen));
        assert_eq!(resolve_icon_status_kind(None, true), Some(IconStatusKind::Unseen));
        assert_eq!(resolve_icon_status_kind(Some("working"), false), None);
        assert_eq!(resolve_icon_status_kind(Some("done"), false), Some(IconStatusKind::Done));
        assert_eq!(resolve_icon_status_kind(None, false), None);
    }
}
