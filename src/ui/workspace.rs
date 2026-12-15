use crate::config::{
    normalize_host_url_for_backend, normalize_jump_hops, split_inline_jump, AppAction, AppConfig,
    HostBackend, HostConfig, JumpHopConfig, Shortcut, WindowsShortcutPreset, WorkingIconEffect,
};
use crate::discovery::DiscoveredRemote;
use crate::herdr::client::local_herdr_available;
use crate::menu;
use crate::onboarding::{
    herdr_core_install_command, probe_local_daemons, rex_install_command, start_local_herdr_core,
    start_local_rex, LocalDaemonProbe,
};
use crate::rex::protocol::{status_rank, LayoutNode, SessionSummary, WindowView};
use crate::shells::{RemoteOs, ShellProfile};
use crate::state::host::{
    block_title, block_title_with_label, custom_block_label, custom_window_label, display_program,
    format_relative_time, now_epoch_ms, pretty_path, program_name, representative_block,
    split_block_title_parts, split_window_title_parts, window_title, Backend, BlockMeta,
    ConnStatus, HostCommand, HostSnapshot,
};
use crate::ui::drag::{
    compute_smart_reorder_before, should_insert_after, DragGhostView, DragHost, DragPane,
    DragSession, DragTab,
};
use crate::ui::glyphs::{
    program_accent_color, resolve_icon_status_kind, retty_dino_icon, rex_tinted_glyph,
    SessionIconCandidate,
};
use crate::ui::i18n::Lang;
use crate::ui::icons::{
    hover_tooltip, icon_alert, icon_arrow_down, icon_arrow_up, icon_close, icon_command,
    icon_edit, icon_eye, icon_filter, icon_float, icon_git_branch, icon_globe, icon_laptop,
    icon_new_float, icon_pin, icon_plus, icon_refresh, icon_search, icon_settings, icon_sidebar,
    icon_split_down, icon_split_right, icon_sun, icon_win_close, icon_win_maximize,
    icon_win_minimize, icon_zoom,
};
use crate::ui::terminal_view::TerminalView;
use crate::ui::theme::{
    pane_corner_badge, program_badge, stacked_program_badges, vertical_session_badges, Theme,
};
use crate::updater::{
    check_latest_release, download_and_install, ReleaseUpdate, UpdateCheckOutcome,
    UpdateInstallStage, UpdateStatus, CURRENT_VERSION,
};
use gpui::{
    canvas, div, ease_out_quint, point, prelude::*, px, relative, rgb, rgba, Animation,
    AnimationExt, AnyElement, Bounds, BoxShadow, ClipboardItem, Context, DragMoveEvent,
    ElementInputHandler, Entity, EntityInputHandler, FocusHandle, Focusable, FontWeight, Hsla,
    IntoElement, KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    PathBuilder, Pixels, Point, Render, ScrollHandle, ShapedLine, SharedString, TextRun,
    UTF16Selection, Window, WindowAppearance, WindowControlArea,
};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

const SIDEBAR_WIDTH: f32 = 244.0;
const PANE_CORNER_RADIUS: f32 = if cfg!(target_os = "macos") { 12.0 } else { 8.0 };
const PANE_CORNER_ICON_SIZE: f32 = 22.0;
const PANE_CORNER_ICON_INSET: f32 = 4.0;
const PANE_HEADER_HEIGHT: f32 = 30.0; // midline = 15.0px == 4.0 + 22.0 / 2.0
/// Top-left cutout pocket dimensions around the floating 22×22 pane icon (`4 + 22 + 5px` concentric gap).
const PANE_NOTCH_SIZE: f32 = 31.0;
const PANE_NOTCH_OUTER_R: f32 = 8.0;
/// Concave fillet radius (`~6.0` icon corner radius + `5.0` air gap = `11.0` exact concentric arc).
const PANE_NOTCH_INNER_R: f32 = 11.0;

/// Build a closed vector path for a pane card whose top-left corner curves smoothly around
/// the floating process/agent icon (`[o]`).
///
/// Uses Minkowski-invariant quarter-circle cubic Béziers (`k = 0.55228475`) so positive `inset`
/// yields an exact inner border stroke and negative `inset` yields exact conformal shadow layers
/// with zero kinks or self-intersections.
fn build_notched_pane_path(
    mut pb: PathBuilder,
    rect: Bounds<Pixels>,
    ro: f32,
    inset: f32,
    dx: f32,
    dy: f32,
) -> Option<gpui::Path> {
    const K: f32 = 0.552_284_75;
    let w = f32::from(rect.size.width);
    let h = f32::from(rect.size.height);
    if w <= 2.0 || h <= 2.0 {
        return None;
    }

    let s = -inset; // positive = outward spread, negative = inward inset
    let x0 = f32::from(rect.origin.x) + dx;
    let y0 = f32::from(rect.origin.y) + dy;
    let xl = x0 - s;
    let xr = x0 + w + s;
    let yt = y0 - s;
    let yb = y0 + h + s;
    let r_out = (ro + s).max(1.0).min((xr - xl) * 0.45).min((yb - yt) * 0.45);

    let nx = PANE_NOTCH_SIZE;
    let ny = PANE_NOTCH_SIZE;
    let rn = PANE_NOTCH_OUTER_R;
    let ri = PANE_NOTCH_INNER_R;
    let can_notch = w >= nx + rn + ro + 4.0 && h >= ny + rn + ro + 4.0;

    if !can_notch {
        pb.move_to(point(px(xl + r_out), px(yt)));
        pb.line_to(point(px(xr - r_out), px(yt)));
        pb.cubic_bezier_to(
            point(px(xr), px(yt + r_out)),
            point(px(xr - r_out + K * r_out), px(yt)),
            point(px(xr), px(yt + r_out - K * r_out)),
        );
        pb.line_to(point(px(xr), px(yb - r_out)));
        pb.cubic_bezier_to(
            point(px(xr - r_out), px(yb)),
            point(px(xr), px(yb - r_out + K * r_out)),
            point(px(xr - r_out + K * r_out), px(yb)),
        );
        pb.line_to(point(px(xl + r_out), px(yb)));
        pb.cubic_bezier_to(
            point(px(xl), px(yb - r_out)),
            point(px(xl + r_out - K * r_out), px(yb)),
            point(px(xl), px(yb - r_out + K * r_out)),
        );
        pb.line_to(point(px(xl), px(yt + r_out)));
        pb.cubic_bezier_to(
            point(px(xl + r_out), px(yt)),
            point(px(xl), px(yt + r_out - K * r_out)),
            point(px(xl + r_out - K * r_out), px(yt)),
        );
        pb.close();
        return pb.build().ok();
    }

    let x_n = x0 + nx - s;
    let y_n = y0 + ny - s;
    let r_n = (rn + s).max(1.0);
    let r_in = (ri - s).max(0.75);

    // 1. Start on top edge immediately after the top-left notch entry arc.
    pb.move_to(point(px(x_n + r_n), px(yt)));
    // 2. Top edge -> top-right convex corner
    pb.line_to(point(px(xr - r_out), px(yt)));
    pb.cubic_bezier_to(
        point(px(xr), px(yt + r_out)),
        point(px(xr - r_out + K * r_out), px(yt)),
        point(px(xr), px(yt + r_out - K * r_out)),
    );
    // 3. Right edge -> bottom-right convex corner
    pb.line_to(point(px(xr), px(yb - r_out)));
    pb.cubic_bezier_to(
        point(px(xr - r_out), px(yb)),
        point(px(xr), px(yb - r_out + K * r_out)),
        point(px(xr - r_out + K * r_out), px(yb)),
    );
    // 4. Bottom edge -> bottom-left convex corner
    pb.line_to(point(px(xl + r_out), px(yb)));
    pb.cubic_bezier_to(
        point(px(xl), px(yb - r_out)),
        point(px(xl + r_out - K * r_out), px(yb)),
        point(px(xl), px(yb - r_out + K * r_out)),
    );
    // 5. Left edge up -> notch left-exit convex corner
    pb.line_to(point(px(xl), px(y_n + r_n)));
    pb.cubic_bezier_to(
        point(px(xl + r_n), px(y_n)),
        point(px(xl), px(y_n + r_n - K * r_n)),
        point(px(xl + r_n - K * r_n), px(y_n)),
    );
    // 6. Notch bottom horizontal shelf -> inner CONCAVE fillet hugging the icon
    pb.line_to(point(px(x_n - r_in), px(y_n)));
    pb.cubic_bezier_to(
        point(px(x_n), px(y_n - r_in)),
        point(px(x_n - r_in + K * r_in), px(y_n)),
        point(px(x_n), px(y_n - r_in + K * r_in)),
    );
    // 7. Notch vertical wall up -> top-entry convex corner back onto top edge
    pb.line_to(point(px(x_n), px(yt + r_n)));
    pb.cubic_bezier_to(
        point(px(x_n + r_n), px(yt)),
        point(px(x_n), px(yt + r_n - K * r_n)),
        point(px(x_n + r_n - K * r_n), px(yt)),
    );
    pb.close();
    pb.build().ok()
}

/// Paint conformal multi-layer Gaussian drop shadow + opaque fill + 1px hairline border
/// for a notched pane card.
fn paint_notched_pane_surface(
    rect: Bounds<Pixels>,
    fill_rgb: u32,
    border_color: Hsla,
    is_dark: bool,
    is_floating: bool,
    window: &mut Window,
) {
    // Multi-layer conformal shadow passes (outermost/faintest first, tightest/strongest last)
    // so the shadow hugs all 4 outer corners AND curves smoothly around the top-left icon cutout.
    let shadow_layers: &[(f32, f32, u32)] = if is_floating {
        if is_dark {
            &[
                (8.5, 6.0, 0x05),
                (6.8, 4.8, 0x07),
                (5.0, 3.6, 0x0B),
                (3.4, 2.5, 0x0F),
                (2.0, 1.6, 0x14),
                (0.8, 0.9, 0x1A),
            ]
        } else {
            &[
                (8.5, 6.0, 0x02),
                (6.8, 4.8, 0x03),
                (5.0, 3.6, 0x04),
                (3.4, 2.5, 0x06),
                (2.0, 1.6, 0x08),
                (0.8, 0.9, 0x0A),
            ]
        }
    } else if cfg!(target_os = "macos") {
        if is_dark {
            &[
                (4.2, 1.8, 0x03),
                (3.0, 1.4, 0x05),
                (2.0, 1.0, 0x07),
                (1.1, 0.7, 0x0A),
                (0.4, 0.5, 0x0D),
            ]
        } else {
            &[
                (4.2, 1.8, 0x02),
                (3.0, 1.4, 0x03),
                (2.0, 1.0, 0x04),
                (1.1, 0.7, 0x05),
                (0.4, 0.5, 0x07),
            ]
        }
    } else if is_dark {
        &[
            (2.6, 1.2, 0x03),
            (1.8, 0.9, 0x05),
            (1.1, 0.6, 0x08),
            (0.4, 0.4, 0x0B),
        ]
    } else {
        &[
            (2.6, 1.2, 0x02),
            (1.8, 0.9, 0x03),
            (1.1, 0.6, 0x04),
            (0.4, 0.4, 0x06),
        ]
    };

    for &(spread, dy, alpha) in shadow_layers {
        if let Some(path) =
            build_notched_pane_path(PathBuilder::fill(), rect, PANE_CORNER_RADIUS, -spread, 0.0, dy)
        {
            window.paint_path(path, rgba(alpha));
        }
    }

    if let Some(fill_path) =
        build_notched_pane_path(PathBuilder::fill(), rect, PANE_CORNER_RADIUS, 0.0, 0.0, 0.0)
    {
        window.paint_path(fill_path, rgb(fill_rgb));
    }

    if let Some(border_path) = build_notched_pane_path(
        PathBuilder::stroke(px(1.0)),
        rect,
        PANE_CORNER_RADIUS,
        0.5,
        0.0,
        0.0,
    ) {
        window.paint_path(border_path, border_color);
    }
}

/// Sample a point at normalized arc-length `t` (`0.0..1.0`, clockwise) along a rounded rectangle
/// perimeter so an orbiting comet moves at constant linear speed across both straights and corners.
fn sample_rounded_rect_point(
    x0: f32,
    y0: f32,
    w: f32,
    h: f32,
    r: f32,
    t: f32,
) -> (f32, f32) {
    let r = r.min(w * 0.5).min(h * 0.5).max(0.0);
    let sx = (w - 2.0 * r).max(0.0);
    let sy = (h - 2.0 * r).max(0.0);
    let arc = std::f32::consts::FRAC_PI_2 * r;
    let total = 2.0 * (sx + sy) + 4.0 * arc;
    if total <= 1e-4 {
        return (x0, y0);
    }
    let mut d = t.rem_euclid(1.0) * total;

    // 1. Top straight
    if d <= sx {
        return (x0 + r + d, y0);
    }
    d -= sx;
    // 2. Top-right arc (-PI/2 -> 0)
    if d <= arc {
        let a = -std::f32::consts::FRAC_PI_2 + (d / arc) * std::f32::consts::FRAC_PI_2;
        return (x0 + w - r + r * a.cos(), y0 + r + r * a.sin());
    }
    d -= arc;
    // 3. Right straight
    if d <= sy {
        return (x0 + w, y0 + r + d);
    }
    d -= sy;
    // 4. Bottom-right arc (0 -> PI/2)
    if d <= arc {
        let a = (d / arc) * std::f32::consts::FRAC_PI_2;
        return (x0 + w - r + r * a.cos(), y0 + h - r + r * a.sin());
    }
    d -= arc;
    // 5. Bottom straight
    if d <= sx {
        return (x0 + w - r - d, y0 + h);
    }
    d -= sx;
    // 6. Bottom-left arc (PI/2 -> PI)
    if d <= arc {
        let a = std::f32::consts::FRAC_PI_2 + (d / arc) * std::f32::consts::FRAC_PI_2;
        return (x0 + r + r * a.cos(), y0 + h - r + r * a.sin());
    }
    d -= arc;
    // 7. Left straight
    if d <= sy {
        return (x0, y0 + h - r - d);
    }
    d -= sy;
    // 8. Top-left arc (PI -> 3PI/2)
    let frac = if arc > 1e-4 { (d / arc).clamp(0.0, 1.0) } else { 0.0 };
    let a = std::f32::consts::PI + frac * std::f32::consts::FRAC_PI_2;
    (x0 + r + r * a.cos(), y0 + r + r * a.sin())
}

fn lerp_rgb_u32(a: u32, b: u32, t: f32) -> u32 {
    let t = t.clamp(0.0, 1.0);
    let mix = |ca: u32, cb: u32| -> u32 {
        ((ca as f32) + ((cb as f32) - (ca as f32)) * t).round().clamp(0.0, 255.0) as u32
    };
    let r = mix((a >> 16) & 0xFF, (b >> 16) & 0xFF);
    let g = mix((a >> 8) & 0xFF, (b >> 8) & 0xFF);
    let bl = mix(a & 0xFF, b & 0xFF);
    (r << 16) | (g << 8) | bl
}

/// Paint a smooth glowing comet tail orbiting around a rounded-square pane icon while `working`.
fn paint_working_icon_comet(
    rect: Bounds<Pixels>,
    progress: f32,
    color_rgb: u32,
    is_dark: bool,
    window: &mut Window,
) {
    let x0 = f32::from(rect.origin.x) + 1.5;
    let y0 = f32::from(rect.origin.y) + 1.5;
    let w = (f32::from(rect.size.width) - 3.0).max(2.0);
    let h = (f32::from(rect.size.height) - 3.0).max(2.0);
    let r = (w * 0.30).clamp(5.5, 7.6);

    // 1. Subtle orbital guide ring around the icon
    {
        const RING_STEPS: usize = 36;
        let mut pb = PathBuilder::stroke(px(1.0));
        let (sx, sy) = sample_rounded_rect_point(x0, y0, w, h, r, 0.0);
        pb.move_to(point(px(sx), px(sy)));
        for i in 1..=RING_STEPS {
            let (px_i, py_i) =
                sample_rounded_rect_point(x0, y0, w, h, r, i as f32 / RING_STEPS as f32);
            pb.line_to(point(px(px_i), px(py_i)));
        }
        pb.close();
        if let Ok(path) = pb.build() {
            let ring_alpha = if is_dark { 0x26 } else { 0x1E };
            window.paint_path(path, rgba((color_rgb << 8) | ring_alpha));
        }
    }

    // 2. Tapering luminous comet tail (outer soft bloom + crisp bright core)
    const TAIL_LEN: f32 = 0.44;
    const SEGS: usize = 28;
    let mut pts = [(0.0f32, 0.0f32); SEGS + 1];
    for (i, slot) in pts.iter_mut().enumerate() {
        let u = i as f32 / SEGS as f32; // 0.0 = tail tip, 1.0 = comet head
        let t = progress - (1.0 - u) * TAIL_LEN;
        *slot = sample_rounded_rect_point(x0, y0, w, h, r, t);
    }

    for i in 0..SEGS {
        let u = (i as f32 + 0.5) / SEGS as f32;
        let ease = u * u;
        let (ax, ay) = pts[i];
        let (bx, by) = pts[i + 1];

        // Outer optical bloom halo
        let glow_w = 1.4 + 3.0 * ease;
        let glow_a = ((if is_dark { 0.34 } else { 0.24 }) * ease * 255.0) as u32;
        if glow_a > 0 {
            let mut pb = PathBuilder::stroke(px(glow_w));
            pb.move_to(point(px(ax), px(ay)));
            pb.line_to(point(px(bx), px(by)));
            if let Ok(path) = pb.build() {
                window.paint_path(path, rgba((color_rgb << 8) | glow_a.min(255)));
            }
        }

        // Core bright light tail (gradually warms toward luminous white near the head)
        let core_w = 0.75 + 1.45 * ease;
        let core_a = (0.94 * ease * 255.0) as u32;
        if core_a > 0 {
            let hot_rgb = lerp_rgb_u32(color_rgb, 0xFFFFFF, u.powi(4) * if is_dark { 0.72 } else { 0.55 });
            let mut pb = PathBuilder::stroke(px(core_w));
            pb.move_to(point(px(ax), px(ay)));
            pb.line_to(point(px(bx), px(by)));
            if let Ok(path) = pb.build() {
                window.paint_path(path, rgba((hot_rgb << 8) | core_a.min(255)));
            }
        }
    }

    // 3. Hot bright comet head point + soft bloom circle
    let (hx, hy) = pts[SEGS];
    let paint_dot = |cx: f32, cy: f32, rad: f32, color: u32, window: &mut Window| {
        const K: f32 = 0.552_284_75;
        let mut pb = PathBuilder::fill();
        pb.move_to(point(px(cx), px(cy - rad)));
        pb.cubic_bezier_to(
            point(px(cx + rad), px(cy)),
            point(px(cx + K * rad), px(cy - rad)),
            point(px(cx + rad), px(cy - K * rad)),
        );
        pb.cubic_bezier_to(
            point(px(cx), px(cy + rad)),
            point(px(cx + rad), px(cy + K * rad)),
            point(px(cx + K * rad), px(cy + rad)),
        );
        pb.cubic_bezier_to(
            point(px(cx - rad), px(cy)),
            point(px(cx - K * rad), px(cy + rad)),
            point(px(cx - rad), px(cy + K * rad)),
        );
        pb.cubic_bezier_to(
            point(px(cx), px(cy - rad)),
            point(px(cx - rad), px(cy - K * rad)),
            point(px(cx - K * rad), px(cy - rad)),
        );
        pb.close();
        if let Ok(path) = pb.build() {
            window.paint_path(path, rgba(color));
        }
    };
    let head_glow_a = if is_dark { 0x48 } else { 0x36 };
    paint_dot(hx, hy, 3.2, (color_rgb << 8) | head_glow_a, window);
    let head_core = lerp_rgb_u32(color_rgb, 0xFFFFFF, if is_dark { 0.85 } else { 0.72 });
    paint_dot(hx, hy, 1.45, (head_core << 8) | 0xF5, window);
}

/// Build a closed rounded-rectangle stroked path for the full-perimeter breathing ring.
fn build_rounded_ring_path(
    x0: f32,
    y0: f32,
    w: f32,
    h: f32,
    r: f32,
    stroke_w: f32,
) -> Option<gpui::Path> {
    const K: f32 = 0.552_284_75;
    let r = r.min(w * 0.48).min(h * 0.48).max(1.0);
    let xr = x0 + w;
    let yb = y0 + h;
    let mut pb = PathBuilder::stroke(px(stroke_w));
    pb.move_to(point(px(x0 + r), px(y0)));
    pb.line_to(point(px(xr - r), px(y0)));
    pb.cubic_bezier_to(
        point(px(xr), px(y0 + r)),
        point(px(xr - r + K * r), px(y0)),
        point(px(xr), px(y0 + r - K * r)),
    );
    pb.line_to(point(px(xr), px(yb - r)));
    pb.cubic_bezier_to(
        point(px(xr - r), px(yb)),
        point(px(xr), px(yb - r + K * r)),
        point(px(xr - r + K * r), px(yb)),
    );
    pb.line_to(point(px(x0 + r), px(yb)));
    pb.cubic_bezier_to(
        point(px(x0), px(yb - r)),
        point(px(x0 + r - K * r), px(yb)),
        point(px(x0), px(yb - r + K * r)),
    );
    pb.line_to(point(px(x0), px(y0 + r)));
    pb.cubic_bezier_to(
        point(px(x0 + r), px(y0)),
        point(px(x0), px(y0 + r - K * r)),
        point(px(x0 + r - K * r), px(y0)),
    );
    pb.close();
    pb.build().ok()
}

/// Paint a smooth full-perimeter luminous breathing ring around a rounded-square pane icon.
fn paint_working_icon_breathe(
    rect: Bounds<Pixels>,
    progress: f32,
    color_rgb: u32,
    is_dark: bool,
    window: &mut Window,
) {
    let x0 = f32::from(rect.origin.x) + 1.5;
    let y0 = f32::from(rect.origin.y) + 1.5;
    let w = (f32::from(rect.size.width) - 3.0).max(2.0);
    let h = (f32::from(rect.size.height) - 3.0).max(2.0);
    let r = (w * 0.30).clamp(5.5, 7.6);
    // Smooth cosine breath: 0.0 -> 1.0 -> 0.0
    let breath = 0.5 - 0.5 * (progress * std::f32::consts::TAU).cos();

    // 1. Wide ambient aura
    let aura_w = 3.2 + 2.4 * breath;
    let aura_a = ((if is_dark { 0.10 + 0.24 * breath } else { 0.08 + 0.18 * breath }) * 255.0) as u32;
    if let Some(p) = build_rounded_ring_path(x0, y0, w, h, r, aura_w) {
        window.paint_path(p, rgba((color_rgb << 8) | aura_a.min(255)));
    }
    // 2. Mid optical bloom ring
    let bloom_w = 1.8 + 1.3 * breath;
    let bloom_a = ((if is_dark { 0.18 + 0.36 * breath } else { 0.14 + 0.28 * breath }) * 255.0) as u32;
    if let Some(p) = build_rounded_ring_path(x0, y0, w, h, r, bloom_w) {
        window.paint_path(p, rgba((color_rgb << 8) | bloom_a.min(255)));
    }
    // 3. Crisp luminous core rim (warms gently toward white at peak breath)
    let core_w = 1.0 + 0.65 * breath;
    let core_a = ((0.34 + 0.62 * breath) * 255.0) as u32;
    let core_rgb = lerp_rgb_u32(
        color_rgb,
        0xFFFFFF,
        breath * breath * if is_dark { 0.55 } else { 0.42 },
    );
    if let Some(p) = build_rounded_ring_path(x0, y0, w, h, r, core_w) {
        window.paint_path(p, rgba((core_rgb << 8) | core_a.min(255)));
    }
}

fn render_working_icon_effect(
    effect: WorkingIconEffect,
    anim_id: SharedString,
    color_rgb: u32,
    is_dark: bool,
    left_px: f32,
    top_px: f32,
    size_px: f32,
    animated: bool,
) -> Option<AnyElement> {
    let duration_ms = match effect {
        WorkingIconEffect::Comet => 1450,
        WorkingIconEffect::Breathe => 1900,
        WorkingIconEffect::Off => return None,
    };
    let base = div()
        .absolute()
        .left(px(left_px))
        .top(px(top_px))
        .w(px(size_px))
        .h(px(size_px));
    if !animated {
        // Window is unfocused: paint a static subtle halo with zero CADisplayLink / animation ticks.
        return Some(
            base.child(
                canvas(
                    |_, _, _| {},
                    move |rect, _, window, _| {
                        paint_working_icon_breathe(rect, 0.35, color_rgb, is_dark, window);
                    },
                )
                .size_full(),
            )
            .into_any_element(),
        );
    }
    Some(
        base.with_animation(
            anim_id,
            Animation::new(Duration::from_millis(duration_ms)).repeat(),
            move |wrap, delta| {
                wrap.child(
                    canvas(
                        |_, _, _| {},
                        move |rect, _, window, _| match effect {
                            WorkingIconEffect::Comet => {
                                paint_working_icon_comet(rect, delta, color_rgb, is_dark, window);
                            }
                            WorkingIconEffect::Breathe => {
                                paint_working_icon_breathe(rect, delta, color_rgb, is_dark, window);
                            }
                            WorkingIconEffect::Off => {}
                        },
                    )
                    .size_full(),
                )
            },
        )
        .into_any_element(),
    )
}
#[cfg(target_os = "macos")]
const FONT_CHOICES: &[&str] = &["Menlo", "SF Mono", "JetBrains Mono", "Fira Code", "Hack"];
#[cfg(target_os = "windows")]
const FONT_CHOICES: &[&str] = &["Cascadia Mono", "Consolas", "JetBrains Mono", "Fira Code", "Hack"];
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
const FONT_CHOICES: &[&str] = &[
    "Noto Sans Mono",
    "Fira Code",
    "Hack",
    "JetBrains Mono",
    "DejaVu Sans Mono",
    "Liberation Mono",
    "Adwaita Mono",
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum SettingsTab {
    General,
    Appearance,
    Shortcuts,
    Hosts,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AddHostPopupTab {
    Manual,
    Discover,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum PinnedSidebarPanel {
    Waiting,
    Git,
}

struct ActivityItem {
    host_id: String,
    session_id: String,
    window_id: String,
    block_id: String,
    host_label: String,
    session_label: String,
    tab_label: String,
    title: String,
    detail: String,
    program: String,
    state: String,
    /// Primary status priority: 5=blocked, 4=error, 3=working, 2=done, 1=idle-agent, 0=terminal
    status_priority: u8,
    /// Secondary sort key: most recent activity timestamp (ms since epoch)
    last_activity_ms: u64,
}

struct GitWorktreeRow {
    path: String,
    dir_name: String,
    branch: String,
    is_main: bool,
    is_active: bool,
    session_id: String,
    session_label: String,
    tab_window_id: Option<String>,
    tab_count: usize,
}

struct GitRepoGroup {
    host_id: String,
    host_label: String,
    default_session_id: Option<String>,
    repo_root: String,
    repo_name: String,
    worktrees: Vec<GitWorktreeRow>,
}

#[derive(Clone)]
struct ExitingSession {
    host_id: String,
    session_id: String,
    label: String,
}

#[derive(Clone)]
struct ExitingTab {
    host_id: String,
    session_id: String,
    window_id: String,
    title: String,
    program: String,
}

#[derive(Clone, Debug)]
struct PendingShortcutConflict {
    target_action: AppAction,
    replace_idx: Option<usize>,
    shortcut: Shortcut,
    conflicts: Vec<AppAction>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FloatingDragMode {
    Move,
    ResizeE,
    ResizeW,
    ResizeS,
    ResizeSE,
    ResizeSW,
}

#[derive(Clone)]
struct FloatingDragState {
    host_id: String,
    session_id: String,
    window_id: String,
    layer_id: String,
    mode: FloatingDragMode,
    start_mouse: Point<Pixels>,
    start_bounds: [f64; 4],
    live_bounds: [f64; 4],
    dirty: bool,
}

#[derive(Clone)]
struct SplitDragState {
    host_id: String,
    session_id: String,
    window_id: String,
    split_key: String,
    direction: String,
    before_block_id: String,
    after_block_id: String,
    is_horizontal: bool,
    container_bounds: Bounds<Pixels>,
    live_ratio: f64,
    dirty: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PaneDropZone {
    Left,
    Right,
    Top,
    Bottom,
    Center,
}

fn compute_pane_drop_zone(pos: Point<Pixels>, bounds: Bounds<Pixels>) -> PaneDropZone {
    let w = f32::from(bounds.size.width).max(1.0);
    let h = f32::from(bounds.size.height).max(1.0);
    let rx = ((f32::from(pos.x) - f32::from(bounds.origin.x)) / w).clamp(0.0, 1.0);
    let ry = ((f32::from(pos.y) - f32::from(bounds.origin.y)) / h).clamp(0.0, 1.0);
    if (0.26..=0.74).contains(&rx) && (0.26..=0.74).contains(&ry) {
        return PaneDropZone::Center;
    }
    let dl = rx;
    let dr = 1.0 - rx;
    let dt = ry;
    let db = 1.0 - ry;
    let min_d = dl.min(dr).min(dt).min(db);
    if (min_d - dl).abs() < f32::EPSILON {
        PaneDropZone::Left
    } else if (min_d - dr).abs() < f32::EPSILON {
        PaneDropZone::Right
    } else if (min_d - dt).abs() < f32::EPSILON {
        PaneDropZone::Top
    } else {
        PaneDropZone::Bottom
    }
}

fn first_leaf_block_id(node: &LayoutNode) -> Option<String> {
    if let Some(ref bid) = node.block_id {
        return Some(bid.clone());
    }
    if let Some(ref split) = node.split {
        return first_leaf_block_id(&split.before).or_else(|| first_leaf_block_id(&split.after));
    }
    None
}

#[derive(Clone, Debug)]
enum RenameTarget {
    Session { host_id: String, session_id: String },
    Window { host_id: String, session_id: String, window_id: String },
    Block { host_id: String, session_id: String, block_id: String },
}

#[derive(Clone, Debug)]
enum ContextMenuKind {
    AppMenu,
    Session {
        host_id: String,
        session_id: String,
        current_label: String,
        git_repo: Option<(String, String)>,
    },
    Worktree {
        host_id: String,
        session_id: String,
        repo_root: String,
        repo_name: String,
        worktree_path: String,
        dir_name: String,
        branch: String,
        is_main: bool,
        tab_count: usize,
    },
    Tab {
        host_id: String,
        session_id: String,
        window_id: String,
        current_label: String,
        title: String,
        program: String,
    },
    Pane {
        host_id: String,
        session_id: String,
        window_id: String,
        block_id: String,
        current_label: String,
        is_floating: bool,
        can_float: bool,
        anchor_tiled_block_id: Option<String>,
    },
}

#[derive(Clone, Debug)]
struct ContextMenuState {
    position: Point<Pixels>,
    kind: ContextMenuKind,
}

struct RenameDialogState {
    target: RenameTarget,
    input: Entity<TextInputView>,
}

struct TerminalSearchState {
    host_id: String,
    block_id: String,
    query: String,
    input: Entity<TextInputView>,
}

enum WorktreeModalState {
    Create {
        host_id: String,
        session_id: String,
        repo_root: String,
        repo_name: String,
        branch_input: Entity<TextInputView>,
        path_input: Entity<TextInputView>,
        path_edited_manually: bool,
        open_in_new_tab: bool,
        submitting: bool,
        request_id: Option<u64>,
        error: Option<String>,
    },
    Delete {
        host_id: String,
        session_id: String,
        repo_root: String,
        worktree_path: String,
        dir_name: String,
        branch: String,
        tab_count: usize,
        force: bool,
        close_tabs: bool,
        submitting: bool,
        request_id: Option<u64>,
        error: Option<String>,
    },
}

/// One row in the multi-hop SSH Jump editor (hop host address + optional per-hop password).
struct JumpHopRowState {
    id: u64,
    host: Entity<TextInputView>,
    password: Entity<TextInputView>,
}

/// Live `TextInputView`-backed form state for Add Host and inline Edit Host.
struct HostFormState {
    label: Entity<TextInputView>,
    address: Entity<TextInputView>,
    password: Entity<TextInputView>,
    hops: Vec<JumpHopRowState>,
    next_hop_id: u64,
}

/// Reusable IME-capable single-line text input with full cursor, selection, click-to-position,
/// drag-selection, horizontal caret scrolling, optional password masking with Show/Hide toggle,
/// Word/Line navigation, Cmd/Ctrl+A/C/X/V, Tab/Shift+Tab cycling, Enter, and Esc.
struct TextInputView {
    id: SharedString,
    text: String,
    anchor: usize,
    cursor: usize,
    marked_text: Option<String>,
    placeholder: SharedString,
    theme: Theme,
    height: f32,
    font_size: f32,
    borderless: bool,
    masked: bool,
    revealed: bool,
    reveal_label: SharedString,
    hide_label: SharedString,
    mouse_selecting: bool,
    focus_handle: FocusHandle,
    bounds: Rc<Cell<Bounds<Pixels>>>,
    last_shaped: Rc<RefCell<Option<ShapedLine>>>,
    scroll_x: Cell<f32>,
    on_change: Option<Box<dyn Fn(String, &mut Window, &mut gpui::App)>>,
    on_submit: Option<Box<dyn Fn(String, &mut Window, &mut gpui::App)>>,
    on_shift_submit: Option<Box<dyn Fn(String, &mut Window, &mut gpui::App)>>,
    on_cancel: Option<Box<dyn Fn(&mut Window, &mut gpui::App)>>,
    on_tab: Option<Box<dyn Fn(bool, &mut Window, &mut gpui::App)>>,
}

impl TextInputView {
    fn new_input(
        id: impl Into<SharedString>,
        initial: String,
        placeholder: impl Into<SharedString>,
        theme: Theme,
        select_all: bool,
        cx: &mut Context<Self>,
    ) -> Self {
        let len = initial.len();
        Self {
            id: id.into(),
            text: initial,
            anchor: if select_all { 0 } else { len },
            cursor: len,
            marked_text: None,
            placeholder: placeholder.into(),
            theme,
            height: 30.0,
            font_size: 12.0,
            borderless: false,
            masked: false,
            revealed: false,
            reveal_label: "Show".into(),
            hide_label: "Hide".into(),
            mouse_selecting: false,
            focus_handle: cx.focus_handle(),
            bounds: Rc::new(Cell::new(Bounds::default())),
            last_shaped: Rc::new(RefCell::new(None)),
            scroll_x: Cell::new(0.0),
            on_change: None,
            on_submit: None,
            on_shift_submit: None,
            on_cancel: None,
            on_tab: None,
        }
    }

    fn is_hidden_password(&self) -> bool {
        self.masked && !self.revealed
    }

    fn display_text(&self) -> String {
        if self.is_hidden_password() {
            "•".repeat(self.text.chars().count())
        } else {
            self.text.clone()
        }
    }

    fn text_byte_to_display_byte(&self, byte_idx: usize) -> usize {
        let clamped = byte_idx.min(self.text.len());
        if self.is_hidden_password() {
            self.text[..clamped].chars().count() * "•".len()
        } else {
            clamped
        }
    }

    fn display_byte_to_text_byte(&self, disp_idx: usize) -> usize {
        if self.is_hidden_password() {
            let bullet_len = "•".len();
            let char_idx = disp_idx / bullet_len;
            self.text
                .char_indices()
                .nth(char_idx)
                .map(|(i, _)| i)
                .unwrap_or(self.text.len())
        } else {
            let mut clamped = disp_idx.min(self.text.len());
            while clamped > 0 && !self.text.is_char_boundary(clamped) {
                clamped -= 1;
            }
            clamped
        }
    }

    fn byte_index_for_x(&self, window_x: Pixels) -> usize {
        let bounds = self.bounds.get();
        let pad_l = if self.borderless { 0.0 } else { 10.0 };
        let local_x = (f32::from(window_x - bounds.origin.x) - pad_l + self.scroll_x.get()).max(0.0);
        if let Some(ref shaped) = *self.last_shaped.borrow() {
            let disp_idx = shaped.closest_index_for_x(px(local_x));
            return self.display_byte_to_text_byte(disp_idx);
        }
        self.text.len()
    }

    fn selection_range(&self) -> std::ops::Range<usize> {
        let a = self.anchor.min(self.text.len());
        let c = self.cursor.min(self.text.len());
        a.min(c)..a.max(c)
    }

    fn has_selection(&self) -> bool {
        self.anchor != self.cursor
    }

    fn prev_char_boundary(&self, idx: usize) -> usize {
        self.text[..idx.min(self.text.len())]
            .char_indices()
            .next_back()
            .map(|(i, _)| i)
            .unwrap_or(0)
    }

    fn next_char_boundary(&self, idx: usize) -> usize {
        let clamped = idx.min(self.text.len());
        self.text[clamped..]
            .chars()
            .next()
            .map(|c| clamped + c.len_utf8())
            .unwrap_or(self.text.len())
    }

    fn prev_word_boundary(&self, idx: usize) -> usize {
        let slice = &self.text[..idx.min(self.text.len())];
        let mut iter = slice.char_indices().rev().peekable();
        while let Some(&(_, c)) = iter.peek() {
            if c.is_whitespace() {
                iter.next();
            } else {
                break;
            }
        }
        let mut pos = 0;
        for (i, c) in iter {
            if c.is_whitespace() || matches!(c, '/' | '-' | '_' | '@' | ':' | '.') {
                pos = i + c.len_utf8();
                break;
            }
            pos = i;
        }
        pos
    }

    fn next_word_boundary(&self, idx: usize) -> usize {
        let clamped = idx.min(self.text.len());
        let slice = &self.text[clamped..];
        let mut iter = slice.char_indices().peekable();
        while let Some(&(_, c)) = iter.peek() {
            if c.is_whitespace() {
                iter.next();
            } else {
                break;
            }
        }
        for (i, c) in iter {
            if c.is_whitespace() || matches!(c, '/' | '-' | '_' | '@' | ':' | '.') {
                return clamped + i;
            }
        }
        self.text.len()
    }

    fn byte_to_utf16(&self, byte_idx: usize) -> usize {
        self.text[..byte_idx.min(self.text.len())]
            .encode_utf16()
            .count()
    }

    fn utf16_to_byte(&self, utf16_idx: usize) -> usize {
        let mut u16_count = 0usize;
        for (byte_idx, ch) in self.text.char_indices() {
            if u16_count >= utf16_idx {
                return byte_idx;
            }
            u16_count += ch.len_utf16();
        }
        self.text.len()
    }

    fn delete_selection(&mut self) -> bool {
        let range = self.selection_range();
        if range.is_empty() {
            return false;
        }
        self.text.replace_range(range.clone(), "");
        self.cursor = range.start;
        self.anchor = range.start;
        true
    }

    fn insert_text(&mut self, incoming: &str) {
        let clean: String = incoming.chars().filter(|c| !c.is_control()).collect();
        let range = self.selection_range();
        self.text.replace_range(range.clone(), &clean);
        let new_pos = range.start + clean.len();
        self.cursor = new_pos;
        self.anchor = new_pos;
    }

    fn select_all(&mut self) {
        self.anchor = 0;
        self.cursor = self.text.len();
    }

    fn set_text(&mut self, text: String, cx: &mut Context<Self>) {
        let len = text.len();
        self.text = text;
        self.cursor = len;
        self.anchor = len;
        self.marked_text = None;
        self.scroll_x.set(0.0);
        cx.notify();
    }

    fn move_cursor(&mut self, pos: usize, extend_selection: bool) {
        let clamped = pos.min(self.text.len());
        self.cursor = clamped;
        if !extend_selection {
            self.anchor = clamped;
        }
    }

    fn emit_change(&self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(ref cb) = self.on_change {
            cb(self.text.clone(), window, cx);
        }
    }

    fn copy_selected_to_clipboard(&self, cx: &mut gpui::App) {
        if self.is_hidden_password() {
            return;
        }
        let range = self.selection_range();
        let copied = if range.is_empty() {
            self.text.clone()
        } else {
            self.text[range].to_string()
        };
        if !copied.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(copied));
        }
    }

    fn paste_from_clipboard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.marked_text = None;
        if let Some(item) = cx.read_from_clipboard() {
            if let Some(pasted) = item.text() {
                self.insert_text(&pasted);
                self.emit_change(window, cx);
                cx.notify();
            }
        }
    }
}

impl Focusable for TextInputView {
    fn focus_handle(&self, _cx: &gpui::App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl EntityInputHandler for TextInputView {
    fn text_for_range(
        &mut self,
        range: std::ops::Range<usize>,
        adjusted_range: &mut Option<std::ops::Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        let start = self.utf16_to_byte(range.start);
        let end = self.utf16_to_byte(range.end);
        let clamped = start.min(end)..start.max(end);
        *adjusted_range = Some(self.byte_to_utf16(clamped.start)..self.byte_to_utf16(clamped.end));
        Some(self.text[clamped].to_string())
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let sel = self.selection_range();
        Some(UTF16Selection {
            range: self.byte_to_utf16(sel.start)..self.byte_to_utf16(sel.end),
            reversed: self.cursor < self.anchor,
        })
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<std::ops::Range<usize>> {
        self.marked_text.as_ref().map(|m| {
            let base = self.byte_to_utf16(self.selection_range().start);
            base..base + m.encode_utf16().count()
        })
    }

    fn unmark_text(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if self.marked_text.take().is_some() {
            cx.notify();
        }
    }

    fn replace_text_in_range(
        &mut self,
        range: Option<std::ops::Range<usize>>,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.marked_text = None;
        let clean: String = text.chars().filter(|c| !c.is_control()).collect();
        if let Some(r16) = range {
            let s = self.utf16_to_byte(r16.start);
            let e = self.utf16_to_byte(r16.end);
            let br = s.min(e)..s.max(e);
            self.text.replace_range(br.clone(), &clean);
            let pos = br.start + clean.len();
            self.cursor = pos;
            self.anchor = pos;
        } else {
            self.insert_text(&clean);
        }
        self.emit_change(window, cx);
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<std::ops::Range<usize>>,
        new_text: &str,
        _new_selected_range: Option<std::ops::Range<usize>>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(r16) = range {
            let s = self.utf16_to_byte(r16.start);
            let e = self.utf16_to_byte(r16.end);
            let br = s.min(e)..s.max(e);
            if !br.is_empty() {
                self.text.replace_range(br.clone(), "");
                self.cursor = br.start;
                self.anchor = br.start;
            }
        } else if !new_text.is_empty() {
            self.delete_selection();
        }
        self.marked_text = if new_text.is_empty() {
            None
        } else {
            Some(new_text.to_string())
        };
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        _range_utf16: std::ops::Range<usize>,
        element_bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        Some(element_bounds)
    }

    fn character_index_for_point(
        &mut self,
        point: Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        let byte_idx = self.byte_index_for_x(point.x);
        Some(self.byte_to_utf16(byte_idx))
    }
}

impl Render for TextInputView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.theme;
        let focus = self.focus_handle.clone();
        let entity = cx.entity().clone();
        let bounds_cell = self.bounds.clone();
        let preedit = self.marked_text.clone();
        let placeholder = self.placeholder.clone();
        let display = self.display_text();
        let sel = self.selection_range();
        let d_start = self.text_byte_to_display_byte(sel.start);
        let d_end = self.text_byte_to_display_byte(sel.end);
        let d_cursor = self.text_byte_to_display_byte(self.cursor);

        let before = display[..d_start].to_string();
        let selected = display[d_start..d_end].to_string();
        let after = display[d_end..].to_string();
        let is_empty = self.text.is_empty() && preedit.is_none();
        let has_sel = !selected.is_empty();
        let focused = self.focus_handle.is_focused(window);
        let sel_bg = rgba((t.accent << 8) | if t.dark { 0x5A } else { 0x3D });
        let show_toggle = self.masked && !self.text.is_empty();
        let pad_l = if self.borderless { 0.0 } else { 10.0 };
        let right_pad = if show_toggle {
            48.0
        } else if self.borderless {
            2.0
        } else {
            10.0
        };

        // Shape the displayed line for accurate click-to-position and horizontal caret auto-scroll
        let run = TextRun {
            len: display.len(),
            font: window.text_style().font(),
            color: rgb(t.text).into(),
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let runs = [run];
        let shaped = window.text_system().shape_line(
            display.clone().into(),
            px(self.font_size),
            if display.is_empty() { &[] } else { &runs },
            None,
        );
        let caret_x = f32::from(shaped.x_for_index(d_cursor));
        let total_w = f32::from(shaped.width);
        let box_w = f32::from(self.bounds.get().size.width);
        let vis_w = (box_w - pad_l - right_pad).max(40.0);
        let mut sx = self.scroll_x.get();
        if total_w <= vis_w {
            sx = 0.0;
        } else {
            if caret_x - sx > vis_w - 4.0 {
                sx = caret_x - (vis_w - 4.0);
            } else if caret_x - sx < 2.0 {
                sx = (caret_x - 2.0).max(0.0);
            }
            sx = sx.clamp(0.0, (total_w - vis_w + 6.0).max(0.0));
        }
        self.scroll_x.set(sx);
        *self.last_shaped.borrow_mut() = Some(shaped);

        let toggle_id = SharedString::from(format!("{}-pw-toggle", self.id));
        let toggle_lbl = if self.revealed {
            self.hide_label.clone()
        } else {
            self.reveal_label.clone()
        };

        div()
            .id(self.id.clone())
            .relative()
            .w_full()
            .min_w(px(0.0))
            .h(px(self.height))
            .when(!self.borderless, |el| {
                el.pl(px(10.0))
                    .pr(px(if show_toggle { 6.0 } else { 10.0 }))
                    .rounded(px(7.0))
                    .bg(rgb(t.pane_bg))
                    .border_1()
                    .border_color(rgb(if focused { t.accent } else { t.border }))
            })
            .track_focus(&self.focus_handle)
            .flex()
            .items_center()
            .gap(px(4.0))
            .overflow_hidden()
            .cursor_text()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, ev: &MouseDownEvent, window, cx| {
                    window.focus(&this.focus_handle, cx);
                    if ev.click_count >= 2 {
                        this.select_all();
                        this.mouse_selecting = false;
                    } else {
                        let idx = this.byte_index_for_x(ev.position.x);
                        this.move_cursor(idx, ev.modifiers.shift);
                        this.mouse_selecting = true;
                    }
                    cx.notify();
                    cx.stop_propagation();
                }),
            )
            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, cx| {
                if this.mouse_selecting && ev.pressed_button == Some(MouseButton::Left) {
                    let idx = this.byte_index_for_x(ev.position.x);
                    if idx != this.cursor {
                        this.move_cursor(idx, true);
                        cx.notify();
                    }
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, _| {
                    this.mouse_selecting = false;
                }),
            )
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                let ks = &ev.keystroke;
                let primary_mod = if cfg!(target_os = "macos") {
                    ks.modifiers.platform
                } else {
                    ks.modifiers.control
                };
                if this.marked_text.is_some()
                    && !ks.modifiers.platform
                    && !ks.modifiers.control
                    && !ks.modifiers.alt
                {
                    return;
                }
                match ks.key.to_ascii_lowercase().as_str() {
                    "escape" => {
                        cx.stop_propagation();
                        this.marked_text = None;
                        if let Some(ref cb) = this.on_cancel {
                            cb(window, cx);
                        }
                    }
                    "tab" => {
                        if let Some(ref cb) = this.on_tab {
                            cx.stop_propagation();
                            this.marked_text = None;
                            cb(ks.modifiers.shift, window, cx);
                        }
                    }
                    "enter" | "return" => {
                        cx.stop_propagation();
                        if let Some(m) = this.marked_text.take() {
                            this.insert_text(&m);
                            this.emit_change(window, cx);
                        }
                        let val = this.text.clone();
                        if ks.modifiers.shift {
                            if let Some(ref cb) = this.on_shift_submit {
                                cb(val, window, cx);
                            } else if let Some(ref cb) = this.on_submit {
                                cb(val, window, cx);
                            }
                        } else if let Some(ref cb) = this.on_submit {
                            cb(val, window, cx);
                        }
                    }
                    "a" if primary_mod => {
                        cx.stop_propagation();
                        this.marked_text = None;
                        this.select_all();
                        cx.notify();
                    }
                    "c" if primary_mod => {
                        cx.stop_propagation();
                        this.copy_selected_to_clipboard(cx);
                    }
                    "x" if primary_mod => {
                        cx.stop_propagation();
                        if !this.is_hidden_password() {
                            let range = this.selection_range();
                            if !range.is_empty() {
                                cx.write_to_clipboard(ClipboardItem::new_string(
                                    this.text[range].to_string(),
                                ));
                                this.delete_selection();
                                this.emit_change(window, cx);
                                cx.notify();
                            }
                        }
                    }
                    "v" if primary_mod || ks.modifiers.control => {
                        cx.stop_propagation();
                        this.paste_from_clipboard(window, cx);
                    }
                    "left" => {
                        cx.stop_propagation();
                        let shift = ks.modifiers.shift;
                        if !shift && this.has_selection() {
                            let start = this.selection_range().start;
                            this.move_cursor(start, false);
                        } else if cfg!(target_os = "macos") && ks.modifiers.platform {
                            this.move_cursor(0, shift);
                        } else if ks.modifiers.alt
                            || (!cfg!(target_os = "macos") && ks.modifiers.control)
                        {
                            let target = this.prev_word_boundary(this.cursor);
                            this.move_cursor(target, shift);
                        } else {
                            let target = this.prev_char_boundary(this.cursor);
                            this.move_cursor(target, shift);
                        }
                        cx.notify();
                    }
                    "right" => {
                        cx.stop_propagation();
                        let shift = ks.modifiers.shift;
                        if !shift && this.has_selection() {
                            let end = this.selection_range().end;
                            this.move_cursor(end, false);
                        } else if cfg!(target_os = "macos") && ks.modifiers.platform {
                            let len = this.text.len();
                            this.move_cursor(len, shift);
                        } else if ks.modifiers.alt
                            || (!cfg!(target_os = "macos") && ks.modifiers.control)
                        {
                            let target = this.next_word_boundary(this.cursor);
                            this.move_cursor(target, shift);
                        } else {
                            let target = this.next_char_boundary(this.cursor);
                            this.move_cursor(target, shift);
                        }
                        cx.notify();
                    }
                    "home" => {
                        cx.stop_propagation();
                        this.move_cursor(0, ks.modifiers.shift);
                        cx.notify();
                    }
                    "end" => {
                        cx.stop_propagation();
                        let len = this.text.len();
                        this.move_cursor(len, ks.modifiers.shift);
                        cx.notify();
                    }
                    "backspace" => {
                        cx.stop_propagation();
                        let mut changed = false;
                        if this.marked_text.is_some() {
                            this.marked_text = None;
                        } else if this.delete_selection() {
                            changed = true;
                        } else if ks.modifiers.platform {
                            let c = this.cursor;
                            if c > 0 {
                                this.text.replace_range(0..c, "");
                                this.cursor = 0;
                                this.anchor = 0;
                                changed = true;
                            }
                        } else if ks.modifiers.alt
                            || (!cfg!(target_os = "macos") && ks.modifiers.control)
                        {
                            let prev = this.prev_word_boundary(this.cursor);
                            let c = this.cursor;
                            if prev < c {
                                this.text.replace_range(prev..c, "");
                                this.cursor = prev;
                                this.anchor = prev;
                                changed = true;
                            }
                        } else if this.cursor > 0 {
                            let prev = this.prev_char_boundary(this.cursor);
                            let c = this.cursor;
                            this.text.replace_range(prev..c, "");
                            this.cursor = prev;
                            this.anchor = prev;
                            changed = true;
                        }
                        if changed {
                            this.emit_change(window, cx);
                        }
                        cx.notify();
                    }
                    "delete" => {
                        cx.stop_propagation();
                        let mut changed = false;
                        if this.marked_text.is_some() {
                            this.marked_text = None;
                        } else if this.delete_selection() {
                            changed = true;
                        } else if this.cursor < this.text.len() {
                            let next = this.next_char_boundary(this.cursor);
                            let c = this.cursor;
                            this.text.replace_range(c..next, "");
                            changed = true;
                        }
                        if changed {
                            this.emit_change(window, cx);
                        }
                        cx.notify();
                    }
                    "u" if ks.modifiers.control => {
                        cx.stop_propagation();
                        if !this.text.is_empty() || this.marked_text.is_some() {
                            this.text.clear();
                            this.cursor = 0;
                            this.anchor = 0;
                            this.marked_text = None;
                            this.emit_change(window, cx);
                            cx.notify();
                        }
                    }
                    _ => {}
                }
            }))
            .child(
                canvas(
                    move |b, _, _| {
                        bounds_cell.set(b);
                    },
                    move |b, _, window, cx| {
                        window.handle_input(&focus, ElementInputHandler::new(b, entity.clone()), cx);
                    },
                )
                .absolute()
                .inset_0(),
            )
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .overflow_hidden()
                    .flex()
                    .items_center()
                    .child(
                        div()
                            .ml(px(-sx))
                            .flex()
                            .items_center()
                            .whitespace_nowrap()
                            .text_size(px(self.font_size))
                            .text_color(rgb(if is_empty { t.text_faint } else { t.text }))
                            .when(is_empty, |el| {
                                el.when(focused, |row| {
                                    row.child(div().w(px(1.5)).h(px(self.font_size + 2.0)).mr(px(1.0)).bg(rgb(t.accent)))
                                })
                                .child(placeholder)
                            })
                            .when(!is_empty, |el| {
                                el.when(!before.is_empty(), |row| row.child(before))
                                    .when(has_sel, |row| {
                                        row.child(
                                            div()
                                                .rounded(px(2.5))
                                                .bg(sel_bg)
                                                .text_color(rgb(t.text))
                                                .child(selected),
                                        )
                                    })
                                    .when_some(preedit, |row, m| {
                                        row.child(
                                            div()
                                                .bg(rgba(t.accent_soft))
                                                .border_b_1()
                                                .border_color(rgb(t.accent))
                                                .text_color(rgb(t.text))
                                                .child(m),
                                        )
                                    })
                                    .when(!has_sel && focused, |row| {
                                        row.child(div().w(px(1.5)).h(px(self.font_size + 2.0)).bg(rgb(t.accent)))
                                    })
                                    .when(!after.is_empty(), |row| row.child(after))
                            }),
                    ),
            )
            .when(show_toggle, |el| {
                el.child(
                    div()
                        .id(toggle_id)
                        .flex_shrink_0()
                        .px(px(5.0))
                        .py(px(2.0))
                        .rounded(px(4.0))
                        .text_size(px(10.0))
                        .text_color(rgb(t.text_dim))
                        .cursor_pointer()
                        .hover(move |s| s.bg(rgb(t.sidebar_hover)).text_color(rgb(t.text)))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.revealed = !this.revealed;
                            cx.notify();
                        }))
                        .child(toggle_lbl),
                )
            })
    }
}

#[derive(Clone, Debug)]
struct PaneWorktreeHoverState {
    host_id: String,
    session_id: String,
    block_id: String,
    repo_root: String,
    active_wt_norm: String,
    anchor: Point<Pixels>,
    over_trigger: bool,
    over_menu: bool,
    close_gen: u64,
}

#[derive(Clone, Debug)]
struct SavedSelection {
    host_id: String,
    session_id: String,
    window_id: Option<String>,
    block_id: Option<String>,
}

/// Root 3-level Rex macOS-styled workspace:
///   Level 1 (Left Sidebar): Hosts & Sessions (pill rows, drag to reorder, animated collapse)
///   Level 2 (Top Right):    Modern rounded Horizontal Tabs (drag to reorder, drop panes onto tabs or "+")
///   Level 3 (Below Tabs):   Floating rounded-12 Split Pane cards (seamless titlebar sharing pane body bg!)
pub struct WorkspaceView {
    backend: Arc<Backend>,
    config: AppConfig,
    theme: Theme,
    snapshots: Vec<HostSnapshot>,

    selected_host_id: Option<String>,
    selected_session_id: Option<String>,
    selected_window_id: Option<String>,
    hovered_tab_id: Option<String>,
    focused_block_id: Option<String>,
    /// Per-session last selected tab `(host_id, session_id) -> window_id`.
    session_selected_window: HashMap<(String, String), String>,
    /// Per-tab last focused pane `(host_id, session_id, window_id) -> block_id`.
    window_focused_block: HashMap<(String, String, String), String>,

    sidebar_open: bool,
    sidebar_anim_gen: usize,
    pinned_sidebar_panel: Option<PinnedSidebarPanel>,
    sidebar_filter_hovered: bool,
    sidebar_filter_was_shown: bool,
    sidebar_filter_anim_gen: usize,
    sidebar_filter_query: String,
    sidebar_filter_input: Entity<TextInputView>,
    collapsed_hosts: HashSet<String>,
    collapsing_hosts: HashSet<String>,
    host_expand_gen: HashMap<String, usize>,

    // Right-click context menu, Rename modal, Terminal Search bar, & Git Worktree modal
    context_menu: Option<ContextMenuState>,
    rename_dialog: Option<RenameDialogState>,
    terminal_search: Option<TerminalSearchState>,
    last_search_query: String,
    worktree_modal: Option<WorktreeModalState>,
    next_worktree_req_id: u64,

    // Top-bar Eye popover (all waiting/active agents across hosts)
    waiting_open: bool,
    waiting_query: String,
    // Top-bar Git Branch popover (all detected Git repos & worktrees across hosts)
    git_popover_open: bool,
    git_popover_query: String,
    // Hover dropdown anchored below a pane header's worktree badge
    hovered_pane_wt_menu: Option<PaneWorktreeHoverState>,
    pane_wt_hover_seq: u64,
    // Brief visual confirmation after copying a pane's current working directory
    copied_pane_path: Option<(String, String)>,
    copied_pane_path_gen: u64,

    // Top-bar ⌘ Action Menu (command palette with multi-shortcut editing & conflict prompt)
    action_menu_open: bool,
    action_query: String,
    action_selected_idx: usize,
    recording_shortcut: Option<(AppAction, Option<usize>)>,
    shortcut_conflict: Option<PendingShortcutConflict>,

    // Cached TerminalView entities per (host_id, block_id)
    terminals: HashMap<(String, String), Entity<TerminalView>>,
    tab_scroll_handle: ScrollHandle,
    /// When true, the next render focuses the active TerminalView's focus_handle (unless an overlay is open).
    pending_terminal_focus: bool,
    was_overlay_open: bool,
    /// Pending auto-selection targets when the user creates a new session, tab, or split pane.
    pending_focus_new_session: Option<String>,
    pending_focus_new_window: Option<(String, String)>,
    pending_focus_new_block: Option<(String, String)>,
    /// Last active `(host, session, window, block)` loaded from config, restored once its host comes online.
    pending_restore: Option<SavedSelection>,

    // Transition tracking for session/tab/pane add, remove, zoom, and move animations
    seeded_hosts: HashSet<String>,
    known_sessions: HashSet<(String, String)>,
    entering_sessions: HashSet<(String, String)>,
    exiting_sessions: Vec<ExitingSession>,

    known_windows: HashSet<(String, String)>,
    entering_windows: HashSet<(String, String)>,
    exiting_tabs: Vec<ExitingTab>,

    known_blocks: HashMap<(String, String), String>, // (host_id, block_id) -> window_id
    entering_blocks: HashSet<(String, String)>,
    closing_blocks: HashSet<(String, String)>,
    moved_blocks: HashMap<(String, String), usize>,
    move_anim_seq: usize,

    last_zoomed: HashMap<(String, String), Option<String>>, // (host_id, window_id) -> zoomed_block_id
    zoom_anim_gen: usize,

    // Interactive floating pane drag (move / bottom-right resize) + split divider drag + 5-zone pane drop
    floating_drag: Option<FloatingDragState>,
    split_drag: Option<SplitDragState>,
    pane_drop_preview: Option<(String, PaneDropZone)>,
    workspace_body_bounds: Rc<Cell<Bounds<Pixels>>>,

    // Settings & About modal state (General / Appearance / Shortcuts / Hosts)
    system_dark: bool,
    about_open: bool,
    settings_open: Option<SettingsTab>,
    language_dropdown_open: bool,
    shell_picker_open: bool,
    last_window_active: bool,
    window_save_task: Option<gpui::Task<()>>,
    add_host_popup: Option<AddHostPopupTab>,
    editing_host_id: Option<String>,
    host_form: Option<HostFormState>,
    add_host_backend: HostBackend,
    add_host_error: Option<String>,
    copied_host_error_id: Option<String>,
    update_status: UpdateStatus,
    update_proxy_input: Entity<TextInputView>,
    onboarding_grace_done: bool,
    local_probe: LocalDaemonProbe,
    onboarding_starting: Option<&'static str>,
    onboarding_copied: Option<&'static str>,
    onboarding_feedback: Option<(bool, String)>,
    modal_focus: FocusHandle,

    root_focus: FocusHandle,
}

impl WorkspaceView {
    pub fn new(
        backend: Arc<Backend>,
        config: AppConfig,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let system_dark = matches!(
            window.appearance(),
            WindowAppearance::Dark | WindowAppearance::VibrantDark
        );
        let theme = Theme::resolve(
            &config.appearance,
            &config.light_theme,
            &config.dark_theme,
            system_dark,
        );
        backend.set_terminal_theme(theme.terminal_spec());

        cx.observe_window_appearance(window, |this, window, cx| {
            let dark = matches!(
                window.appearance(),
                WindowAppearance::Dark | WindowAppearance::VibrantDark
            );
            if this.system_dark != dark {
                this.system_dark = dark;
                this.apply_resolved_theme(cx);
            }
        })
        .detach();

        // Keep keyboard input focus on the active terminal pane whenever the window
        // regains activation or finishes a titlebar drag/move/resize without an overlay open.
        cx.observe_window_activation(window, |this, window, cx| {
            let active = window.is_window_active();
            this.last_window_active = active;
            if active {
                this.mark_active_window_seen();
                if !this.has_blocking_overlay()
                    && !this.is_sidebar_filter_focused(window, cx)
                {
                    this.pending_terminal_focus = true;
                    this.focus_active_terminal_if_idle(window, cx);
                }
            }
            cx.notify();
        })
        .detach();

        cx.observe_window_bounds(window, |this, window, cx| {
            this.window_save_task = crate::window_state::schedule_save(window, cx);
            if window.is_window_active()
                && !this.has_blocking_overlay()
                && !this.is_sidebar_filter_focused(window, cx)
            {
                this.focus_active_terminal_if_idle(window, cx);
            }
        })
        .detach();

        let snapshots = backend.snapshots();
        let sidebar_open = config.sidebar_open;
        let pending_restore = match (config.last_host_id.clone(), config.last_session_id.clone()) {
            (Some(host_id), Some(session_id)) => Some(SavedSelection {
                host_id,
                session_id,
                window_id: config.last_window_id.clone(),
                block_id: config.last_block_id.clone(),
            }),
            _ => None,
        };
        let root_focus = cx.focus_handle();
        let modal_focus = cx.focus_handle();
        let initial_lang = Lang::resolve(&config.language);
        let filter_placeholder: SharedString = initial_lang
            .pick("Filter", "过滤")
            .into();
        let ws_filter_change = cx.entity().downgrade();
        let ws_filter_cancel = ws_filter_change.clone();
        let sidebar_filter_input = cx.new(|cx| {
            let mut inp = TextInputView::new_input(
                "sidebar-filter-input",
                String::new(),
                filter_placeholder,
                theme,
                false,
                cx,
            );
            inp.height = 24.0;
            inp.font_size = 11.5;
            inp.borderless = true;
            inp.on_change = Some(Box::new(move |val, _w, cx| {
                if let Some(ws) = ws_filter_change.upgrade() {
                    ws.update(cx, |this, cx| {
                        this.sidebar_filter_query = val;
                        cx.notify();
                    });
                }
            }));
            inp.on_cancel = Some(Box::new(move |w, cx| {
                if let Some(ws) = ws_filter_cancel.upgrade() {
                    ws.update(cx, |this, cx| {
                        this.sidebar_filter_query.clear();
                        this.sidebar_filter_input
                            .update(cx, |v, cx| v.set_text(String::new(), cx));
                        this.pending_terminal_focus = true;
                        this.focus_active_terminal_if_idle(w, cx);
                        cx.notify();
                    });
                }
            }));
            inp
        });

        let ws_proxy_change = cx.entity().downgrade();
        let ws_proxy_submit = ws_proxy_change.clone();
        let initial_proxy = config.update_proxy.clone().unwrap_or_default();
        let update_proxy_input = cx.new(|cx| {
            let mut inp = TextInputView::new_input(
                "update-proxy-input",
                initial_proxy,
                "http://127.0.0.1:7890",
                theme,
                false,
                cx,
            );
            inp.height = 28.0;
            inp.font_size = 11.5;
            inp.on_change = Some(Box::new(move |val, _w, cx| {
                if let Some(ws) = ws_proxy_change.upgrade() {
                    ws.update(cx, |this, cx| {
                        this.set_update_proxy(val, cx);
                    });
                }
            }));
            inp.on_submit = Some(Box::new(move |_val, _w, cx| {
                if let Some(ws) = ws_proxy_submit.upgrade() {
                    ws.update(cx, |this, cx| {
                        this.check_for_updates(false, cx);
                    });
                }
            }));
            inp
        });

        let rx = backend.ui_notify_rx.clone();
        cx.spawn(async move |this, cx| {
            while rx.recv().await.is_ok() {
                while rx.try_recv().is_ok() {}
                let ok = this
                    .update(cx, |view, cx| {
                        view.refresh_from_backend(cx);
                    })
                    .is_ok();
                if !ok {
                    break;
                }
            }
        })
        .detach();

        let mut view = Self {
            backend,
            config,
            theme,
            snapshots,
            selected_host_id: None,
            selected_session_id: None,
            selected_window_id: None,
            hovered_tab_id: None,
            focused_block_id: None,
            session_selected_window: HashMap::new(),
            window_focused_block: HashMap::new(),
            sidebar_open,
            sidebar_anim_gen: 0,
            pinned_sidebar_panel: None,
            sidebar_filter_hovered: false,
            sidebar_filter_was_shown: false,
            sidebar_filter_anim_gen: 0,
            sidebar_filter_query: String::new(),
            sidebar_filter_input,
            collapsed_hosts: HashSet::new(),
            collapsing_hosts: HashSet::new(),
            host_expand_gen: HashMap::new(),
            context_menu: None,
            rename_dialog: None,
            terminal_search: None,
            last_search_query: String::new(),
            worktree_modal: None,
            next_worktree_req_id: 1,
            waiting_open: false,
            waiting_query: String::new(),
            git_popover_open: false,
            git_popover_query: String::new(),
            hovered_pane_wt_menu: None,
            pane_wt_hover_seq: 0,
            copied_pane_path: None,
            copied_pane_path_gen: 0,
            action_menu_open: false,
            action_query: String::new(),
            action_selected_idx: 0,
            recording_shortcut: None,
            shortcut_conflict: None,
            terminals: HashMap::new(),
            tab_scroll_handle: ScrollHandle::new(),
            pending_terminal_focus: true,
            was_overlay_open: false,
            pending_focus_new_session: None,
            pending_focus_new_window: None,
            pending_focus_new_block: None,
            pending_restore,
            seeded_hosts: HashSet::new(),
            known_sessions: HashSet::new(),
            entering_sessions: HashSet::new(),
            exiting_sessions: Vec::new(),
            known_windows: HashSet::new(),
            entering_windows: HashSet::new(),
            exiting_tabs: Vec::new(),
            known_blocks: HashMap::new(),
            entering_blocks: HashSet::new(),
            closing_blocks: HashSet::new(),
            moved_blocks: HashMap::new(),
            move_anim_seq: 0,
            last_zoomed: HashMap::new(),
            zoom_anim_gen: 0,
            floating_drag: None,
            split_drag: None,
            pane_drop_preview: None,
            workspace_body_bounds: Rc::new(Cell::new(Bounds::default())),
            system_dark,
            about_open: false,
            settings_open: None,
            language_dropdown_open: false,
            shell_picker_open: false,
            last_window_active: window.is_window_active(),
            window_save_task: None,
            add_host_popup: None,
            editing_host_id: None,
            host_form: None,
            add_host_backend: HostBackend::Rex,
            add_host_error: None,
            copied_host_error_id: None,
            update_status: UpdateStatus::Idle,
            update_proxy_input,
            onboarding_grace_done: false,
            local_probe: LocalDaemonProbe::default(),
            onboarding_starting: None,
            onboarding_copied: None,
            onboarding_feedback: None,
            modal_focus,
            root_focus,
        };
        view.try_restore_last_selection(cx);
        view.ensure_valid_selection();
        // Initial non-blocking probe of local Rex / herdr-core binaries + brief grace timer
        // so returning users never see a flash of the onboarding card while hosts connect.
        view.refresh_local_probe(false, cx);
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(1600))
                .await;
            let _ = this.update(cx, |v, cx| {
                v.onboarding_grace_done = true;
                cx.notify();
            });
            // While no host is online, gently re-check every 3s so starting a local server
            // in an external terminal seamlessly brings Retty online without restarting.
            loop {
                cx.background_executor().timer(Duration::from_secs(3)).await;
                let probe = cx
                    .background_executor()
                    .spawn(async move { (probe_local_daemons(), local_herdr_available()) })
                    .await;
                let keep_polling = this
                    .update(cx, |v, cx| {
                        let any_online = v
                            .snapshots
                            .iter()
                            .any(|h| matches!(h.status, ConnStatus::Online));
                        if any_online {
                            return false;
                        }
                        let (next_probe, hc_running) = probe;
                        if v.local_probe != next_probe {
                            v.local_probe = next_probe;
                            cx.notify();
                        }
                        if hc_running
                            && !v
                                .snapshots
                                .iter()
                                .any(|h| h.config.is_local_herdr_core())
                        {
                            v.backend.send(HostCommand::AddHost {
                                config: HostConfig::local_herdr_core(),
                            });
                        }
                        for h in &v.snapshots {
                            if matches!(h.status, ConnStatus::Offline) {
                                v.backend.send(HostCommand::Reconnect {
                                    host_id: h.config.id.clone(),
                                });
                            }
                        }
                        true
                    })
                    .unwrap_or(false);
                if !keep_polling {
                    break;
                }
            }
        })
        .detach();
        if view.config.auto_check_updates {
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(Duration::from_secs(4)).await;
                let _ = this.update(cx, |v, cx| v.check_for_updates(true, cx));
            })
            .detach();
        }
        view
    }

    fn refresh_local_probe(&mut self, reconnect_offline: bool, cx: &mut Context<Self>) {
        if reconnect_offline {
            self.onboarding_feedback = None;
            for h in &self.snapshots {
                if !matches!(h.status, ConnStatus::Online) {
                    self.backend.send(HostCommand::Reconnect {
                        host_id: h.config.id.clone(),
                    });
                }
            }
        }
        cx.spawn(async move |this, cx| {
            let (probe, hc_running) = cx
                .background_executor()
                .spawn(async move { (probe_local_daemons(), local_herdr_available()) })
                .await;
            let _ = this.update(cx, |v, cx| {
                v.local_probe = probe;
                if reconnect_offline
                    && hc_running
                    && !v
                        .snapshots
                        .iter()
                        .any(|h| h.config.is_local_herdr_core())
                {
                    v.backend.send(HostCommand::AddHost {
                        config: HostConfig::local_herdr_core(),
                    });
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn start_local_daemon(&mut self, kind: &'static str, cx: &mut Context<Self>) {
        if self.onboarding_starting.is_some() {
            return;
        }
        let bin = match kind {
            "rex" => self.local_probe.rex_bin.clone(),
            "herdr-core" => self.local_probe.herdr_core_bin.clone(),
            _ => None,
        };
        let Some(bin) = bin else {
            return;
        };
        self.onboarding_starting = Some(kind);
        self.onboarding_feedback = None;
        cx.notify();

        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    match kind {
                        "rex" => start_local_rex(&bin),
                        _ => start_local_herdr_core(&bin),
                    }
                })
                .await;
            let _ = this.update(cx, |v, cx| {
                v.onboarding_starting = None;
                match res {
                    Ok(msg) => {
                        v.onboarding_feedback = Some((false, msg));
                        if kind == "rex" {
                            if let Some(local_rex) =
                                v.snapshots.iter().find(|h| h.config.is_local_rex())
                            {
                                v.backend.send(HostCommand::Reconnect {
                                    host_id: local_rex.config.id.clone(),
                                });
                            } else {
                                v.backend.send(HostCommand::AddHost {
                                    config: HostConfig::local_default(),
                                });
                            }
                        } else if let Some(local_hc) =
                            v.snapshots.iter().find(|h| h.config.is_local_herdr_core())
                        {
                            v.backend.send(HostCommand::Reconnect {
                                host_id: local_hc.config.id.clone(),
                            });
                        } else {
                            v.backend.send(HostCommand::AddHost {
                                config: HostConfig::local_herdr_core(),
                            });
                        }
                    }
                    Err(err) => {
                        v.onboarding_feedback = Some((true, err));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn copy_onboarding_command(&mut self, key: &'static str, cmd: &str, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(cmd.to_string()));
        self.onboarding_copied = Some(key);
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_secs(2))
                .await;
            let _ = this.update(cx, |v, cx| {
                if v.onboarding_copied == Some(key) {
                    v.onboarding_copied = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn render_empty_workspace(&self, cx: &mut Context<Self>) -> AnyElement {
        let t = self.theme;
        let lang = self.lang();
        let any_connecting = self
            .snapshots
            .iter()
            .any(|h| matches!(h.status, ConnStatus::Connecting));
        let online_host = self
            .snapshots
            .iter()
            .find(|h| matches!(h.status, ConnStatus::Online))
            .cloned();

        // 1. Online host exists, just no session yet -> crisp quick-start card.
        if let Some(host) = online_host {
            let hid = host.config.id.clone();
            let host_label = host.config.label.clone();
            return div()
                .size_full()
                .rounded(px(PANE_CORNER_RADIUS))
                .bg(rgb(t.pane_bg))
                .border_1()
                .border_color(rgb(t.border_subtle))
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(12.0))
                .p(px(24.0))
                .child(retty_dino_icon(40.0))
                .child(
                    div()
                        .text_size(px(16.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(t.text))
                        .child(lang.pick("No active sessions", "当前没有活跃会话")),
                )
                .child(
                    div()
                        .text_size(px(12.5))
                        .text_color(rgb(t.text_dim))
                        .child(format!(
                            "{} · {}",
                            host_label,
                            lang.pick("Create a session to get started", "新建一个会话即可开始")
                        )),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .mt(px(4.0))
                        .child(
                            div()
                                .id("empty-new-session-btn")
                                .px(px(14.0))
                                .py(px(7.0))
                                .rounded(px(8.0))
                                .bg(rgb(t.accent))
                                .text_size(px(12.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(0xFFFFFF))
                                .cursor_pointer()
                                .hover(|s| s.opacity(0.9))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.pending_focus_new_session = Some(hid.clone());
                                    let shell = this.default_shell_for_host(&hid);
                                    this.backend.send(HostCommand::NewSession {
                                        host_id: hid.clone(),
                                        label: None,
                                        shell,
                                    });
                                    cx.notify();
                                }))
                                .child(lang.pick("+ New Session", "+ 新建会话")),
                        )
                        .child(
                            div()
                                .id("empty-add-host-btn")
                                .px(px(12.0))
                                .py(px(7.0))
                                .rounded(px(8.0))
                                .bg(rgb(t.sidebar_hover))
                                .border_1()
                                .border_color(rgb(t.border_subtle))
                                .text_size(px(12.5))
                                .text_color(rgb(t.text))
                                .cursor_pointer()
                                .hover(move |s| s.bg(rgb(t.sidebar_active)))
                                .on_click(cx.listener(|this, _, w, cx| {
                                    this.open_add_host_popup(AddHostPopupTab::Discover, None, w, cx);
                                }))
                                .child(lang.pick("Add Remote Host", "添加远程主机")),
                        ),
                )
                .into_any_element();
        }

        // 2. Startup grace period or still connecting -> quiet connecting state (no setup flash).
        if !self.onboarding_grace_done || any_connecting {
            return div()
                .size_full()
                .rounded(px(PANE_CORNER_RADIUS))
                .bg(rgb(t.pane_bg))
                .border_1()
                .border_color(rgb(t.border_subtle))
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(10.0))
                .child(retty_dino_icon(38.0))
                .child(
                    div()
                        .text_size(px(15.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(t.text))
                        .child("Retty"),
                )
                .child(
                    div()
                        .text_size(px(12.5))
                        .text_color(rgb(t.text_dim))
                        .child(lang.pick("Connecting…", "正在连接…")),
                )
                .into_any_element();
        }

        // 3. No host online after initial probe -> friendly, non-forcing onboarding guide.
        let rex_installed = self.local_probe.rex_bin.is_some();
        let hc_installed = self.local_probe.herdr_core_bin.is_some();
        let starting_rex = self.onboarding_starting == Some("rex");
        let starting_hc = self.onboarding_starting == Some("herdr-core");
        let copied_rex = self.onboarding_copied == Some("rex");
        let copied_hc = self.onboarding_copied == Some("herdr-core");
        let rex_cmd = rex_install_command();
        let hc_cmd = herdr_core_install_command();
        let card_bg = t.sidebar_bg;
        let cmd_bg = if t.dark { 0x16181D } else { 0xF1F3F6 };

        div()
            .id("onboarding-scroll")
            .size_full()
            .rounded(px(PANE_CORNER_RADIUS))
            .bg(rgb(t.pane_bg))
            .border_1()
            .border_color(rgb(t.border_subtle))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .p(px(28.0))
            .child(
                div()
                    .w_full()
                    .max_w(px(640.0))
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(16.0))
                    // Header
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .items_center()
                            .gap(px(8.0))
                            .child(retty_dino_icon(44.0))
                            .child(
                                div()
                                    .text_size(px(19.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(t.text))
                                    .child(lang.pick("Welcome to Retty", "欢迎使用 Retty")),
                            )
                            .child(
                                div()
                                    .max_w(px(520.0))
                                    .text_center()
                                    .text_size(px(12.5))
                                    .line_height(px(18.5))
                                    .text_color(rgb(t.text_dim))
                                    .child(lang.pick(
                                        "Retty is a pure client — a local server is optional. Connect straight to a remote server over SSH, or enable a local server below for local terminals.",
                                        "Retty 是纯客户端，本机不强制安装服务端。你可以直接通过 SSH 连接远程主机；如需在本机开终端，再按需启用以下任一本地服务端。",
                                    )),
                            ),
                    )
                    // Primary CTA row: remote SSH first + Re-check
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(10.0))
                            .child(
                                div()
                                    .id("onboarding-add-remote")
                                    .px(px(15.0))
                                    .py(px(8.0))
                                    .rounded(px(8.0))
                                    .bg(rgb(t.accent))
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(0xFFFFFF))
                                    .cursor_pointer()
                                    .hover(|s| s.opacity(0.9))
                                    .on_click(cx.listener(|this, _, w, cx| {
                                        this.open_add_host_popup(AddHostPopupTab::Discover, None, w, cx);
                                    }))
                                    .child(lang.pick("+ Connect Remote SSH Host", "+ 连接远程 SSH 主机")),
                            )
                            .child(
                                div()
                                    .id("onboarding-recheck")
                                    .px(px(13.0))
                                    .py(px(8.0))
                                    .rounded(px(8.0))
                                    .bg(rgb(t.sidebar_hover))
                                    .border_1()
                                    .border_color(rgb(t.border_subtle))
                                    .text_size(px(12.5))
                                    .text_color(rgb(t.text))
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(rgb(t.sidebar_active)))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.refresh_local_probe(true, cx);
                                    }))
                                    .child(lang.pick("Re-check", "重新检测")),
                            ),
                    )
                    // Section divider for optional local servers
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .items_center()
                            .gap(px(10.0))
                            .mt(px(4.0))
                            .child(div().flex_1().h(px(1.0)).bg(rgb(t.border_subtle)))
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(t.text_dim))
                                    .child(lang.pick(
                                        "Optional · Local Server (for local terminals)",
                                        "可选 · 本地服务端（仅本机终端需要）",
                                    )),
                            )
                            .child(div().flex_1().h(px(1.0)).bg(rgb(t.border_subtle))),
                    )
                    // Side-by-side Rex Server & herdr-core setup cards
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .gap(px(12.0))
                            // Card 1: Rex Server
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .p(px(14.0))
                                    .rounded(px(10.0))
                                    .bg(rgb(card_bg))
                                    .border_1()
                                    .border_color(rgb(t.border_subtle))
                                    .flex()
                                    .flex_col()
                                    .gap(px(10.0))
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .justify_between()
                                            .gap(px(8.0))
                                            .child(
                                                div()
                                                    .flex()
                                                    .items_center()
                                                    .gap(px(7.0))
                                                    .child(program_badge("rex", &t))
                                                    .child(
                                                        div()
                                                            .text_size(px(13.0))
                                                            .font_weight(FontWeight::SEMIBOLD)
                                                            .text_color(rgb(t.text))
                                                            .child("Rex Server"),
                                                    ),
                                            )
                                            .child(
                                                div()
                                                    .px(px(7.0))
                                                    .py(px(2.0))
                                                    .rounded(px(999.0))
                                                    .bg(rgba(if rex_installed {
                                                        (t.blocked << 8) | 0x24
                                                    } else {
                                                        (t.text_dim << 8) | 0x1E
                                                    }))
                                                    .text_size(px(10.5))
                                                    .text_color(rgb(if rex_installed {
                                                        t.blocked
                                                    } else {
                                                        t.text_dim
                                                    }))
                                                    .child(if rex_installed {
                                                        lang.pick("Installed · Stopped", "已安装 · 未启动")
                                                    } else {
                                                        lang.pick("Recommended", "推荐")
                                                    }),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(11.5))
                                            .line_height(px(16.0))
                                            .text_color(rgb(t.text_dim))
                                            .child(lang.pick(
                                                "Full-featured local & remote terminal server with native splits, floating panes, and sync.",
                                                "完整原生服务端，支持分屏、悬浮窗格、多机同步与主题透传。",
                                            )),
                                    )
                                    .when(rex_installed, |el| {
                                        el.child(
                                            div()
                                                .id("onboarding-start-rex")
                                                .w_full()
                                                .py(px(7.0))
                                                .rounded(px(7.0))
                                                .bg(rgb(t.accent))
                                                .text_center()
                                                .text_size(px(12.0))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(rgb(0xFFFFFF))
                                                .cursor_pointer()
                                                .hover(|s| s.opacity(0.9))
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.start_local_daemon("rex", cx);
                                                }))
                                                .child(if starting_rex {
                                                    lang.pick("Starting Rex Server…", "正在启动 Rex Server…")
                                                } else {
                                                    lang.pick("Start Local Rex Server", "一键启动本地 Rex Server")
                                                }),
                                        )
                                    })
                                    .when(!rex_installed, |el| {
                                        el.child(
                                            div()
                                                .w_full()
                                                .p(px(8.0))
                                                .rounded(px(7.0))
                                                .bg(rgb(cmd_bg))
                                                .border_1()
                                                .border_color(rgb(t.border_subtle))
                                                .flex()
                                                .flex_col()
                                                .gap(px(6.0))
                                                .child(
                                                    div()
                                                        .text_size(px(11.0))
                                                        .font_family(self.config.font_family.clone())
                                                        .text_color(rgb(t.text))
                                                        .child(rex_cmd),
                                                )
                                                .child(
                                                    div()
                                                        .flex()
                                                        .justify_end()
                                                        .child(
                                                            div()
                                                                .id("onboarding-copy-rex")
                                                                .px(px(8.0))
                                                                .py(px(3.0))
                                                                .rounded(px(5.0))
                                                                .bg(rgb(t.sidebar_hover))
                                                                .text_size(px(11.0))
                                                                .text_color(rgb(if copied_rex {
                                                                    t.online
                                                                } else {
                                                                    t.text
                                                                }))
                                                                .cursor_pointer()
                                                                .hover(move |s| {
                                                                    s.bg(rgb(t.sidebar_active))
                                                                })
                                                                .on_click(cx.listener(
                                                                    move |this, _, _, cx| {
                                                                        this.copy_onboarding_command(
                                                                            "rex", rex_cmd, cx,
                                                                        );
                                                                    },
                                                                ))
                                                                .child(if copied_rex {
                                                                    lang.pick("Copied ✓", "已复制 ✓")
                                                                } else {
                                                                    lang.pick("Copy Command", "复制安装命令")
                                                                }),
                                                        ),
                                                ),
                                        )
                                    }),
                            )
                            // Card 2: herdr-core
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .p(px(14.0))
                                    .rounded(px(10.0))
                                    .bg(rgb(card_bg))
                                    .border_1()
                                    .border_color(rgb(t.border_subtle))
                                    .flex()
                                    .flex_col()
                                    .gap(px(10.0))
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .justify_between()
                                            .gap(px(8.0))
                                            .child(
                                                div()
                                                    .flex()
                                                    .items_center()
                                                    .gap(px(7.0))
                                                    .child(
                                                        div()
                                                            .w(px(19.0))
                                                            .h(px(19.0))
                                                            .rounded(px(5.0))
                                                            .bg(rgba((t.accent << 8) | 0x28))
                                                            .flex()
                                                            .items_center()
                                                            .justify_center()
                                                            .text_size(px(9.5))
                                                            .font_weight(FontWeight::BOLD)
                                                            .text_color(rgb(t.accent))
                                                            .child("hc"),
                                                    )
                                                    .child(
                                                        div()
                                                            .text_size(px(13.0))
                                                            .font_weight(FontWeight::SEMIBOLD)
                                                            .text_color(rgb(t.text))
                                                            .child("herdr-core"),
                                                    ),
                                            )
                                            .child(
                                                div()
                                                    .px(px(7.0))
                                                    .py(px(2.0))
                                                    .rounded(px(999.0))
                                                    .bg(rgba(if hc_installed {
                                                        (t.blocked << 8) | 0x24
                                                    } else {
                                                        (t.text_dim << 8) | 0x1E
                                                    }))
                                                    .text_size(px(10.5))
                                                    .text_color(rgb(if hc_installed {
                                                        t.blocked
                                                    } else {
                                                        t.text_dim
                                                    }))
                                                    .child(if hc_installed {
                                                        lang.pick("Installed · Stopped", "已安装 · 未启动")
                                                    } else if hc_cmd.is_none() {
                                                        lang.pick("Linux / macOS / WSL", "Linux / macOS / WSL")
                                                    } else {
                                                        lang.pick("Alternative", "轻量可选")
                                                    }),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(11.5))
                                            .line_height(px(16.0))
                                            .text_color(rgb(t.text_dim))
                                            .child(lang.pick(
                                                "Lightweight persistent agent runtime compatible with Herdr / Sheprd workflows.",
                                                "轻量持久化 Agent 终端运行时，兼容 Herdr / Sheprd 生态。",
                                            )),
                                    )
                                    .when(hc_installed, |el| {
                                        el.child(
                                            div()
                                                .id("onboarding-start-hc")
                                                .w_full()
                                                .py(px(7.0))
                                                .rounded(px(7.0))
                                                .bg(rgb(t.sidebar_hover))
                                                .border_1()
                                                .border_color(rgb(t.border_subtle))
                                                .text_center()
                                                .text_size(px(12.0))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(rgb(t.text))
                                                .cursor_pointer()
                                                .hover(move |s| s.bg(rgb(t.sidebar_active)))
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.start_local_daemon("herdr-core", cx);
                                                }))
                                                .child(if starting_hc {
                                                    lang.pick("Starting herdr-core…", "正在启动 herdr-core…")
                                                } else {
                                                    lang.pick("Start Local herdr-core", "一键启动本地 herdr-core")
                                                }),
                                        )
                                    })
                                    .when(!hc_installed, |el| {
                                        if let Some(cmd) = hc_cmd {
                                            el.child(
                                                div()
                                                    .w_full()
                                                    .p(px(8.0))
                                                    .rounded(px(7.0))
                                                    .bg(rgb(cmd_bg))
                                                    .border_1()
                                                    .border_color(rgb(t.border_subtle))
                                                    .flex()
                                                    .flex_col()
                                                    .gap(px(6.0))
                                                    .child(
                                                        div()
                                                            .text_size(px(11.0))
                                                            .font_family(self.config.font_family.clone())
                                                            .text_color(rgb(t.text))
                                                            .child(cmd),
                                                    )
                                                    .child(
                                                        div()
                                                            .flex()
                                                            .justify_end()
                                                            .child(
                                                                div()
                                                                    .id("onboarding-copy-hc")
                                                                    .px(px(8.0))
                                                                    .py(px(3.0))
                                                                    .rounded(px(5.0))
                                                                    .bg(rgb(t.sidebar_hover))
                                                                    .text_size(px(11.0))
                                                                    .text_color(rgb(if copied_hc {
                                                                        t.online
                                                                    } else {
                                                                        t.text
                                                                    }))
                                                                    .cursor_pointer()
                                                                    .hover(move |s| {
                                                                        s.bg(rgb(t.sidebar_active))
                                                                    })
                                                                    .on_click(cx.listener(
                                                                        move |this, _, _, cx| {
                                                                            this.copy_onboarding_command(
                                                                                "herdr-core", cmd, cx,
                                                                            );
                                                                        },
                                                                    ))
                                                                    .child(if copied_hc {
                                                                        lang.pick("Copied ✓", "已复制 ✓")
                                                                    } else {
                                                                        lang.pick("Copy Command", "复制安装命令")
                                                                    }),
                                                            ),
                                                    ),
                                            )
                                        } else {
                                            el.child(
                                                div()
                                                    .text_size(px(11.5))
                                                    .line_height(px(16.0))
                                                    .text_color(rgb(t.text_dim))
                                                    .child(lang.pick(
                                                        "Runs natively on Linux / macOS / WSL. Use “Connect Remote SSH Host” above to attach.",
                                                        "原生运行于 Linux / macOS / WSL，可直接通过上方“连接远程 SSH 主机”接入。",
                                                    )),
                                            )
                                        }
                                    }),
                            ),
                    )
                    // Optional status / error feedback line
                    .when_some(self.onboarding_feedback.clone(), |el, (is_err, msg)| {
                        el.child(
                            div()
                                .w_full()
                                .px(px(12.0))
                                .py(px(7.0))
                                .rounded(px(7.0))
                                .bg(rgba(if is_err {
                                    (t.error << 8) | 0x1E
                                } else {
                                    (t.online << 8) | 0x1E
                                }))
                                .text_size(px(11.5))
                                .text_color(rgb(if is_err { t.error } else { t.online }))
                                .child(msg),
                        )
                    })
                    .child(
                        div()
                            .text_size(px(11.0))
                            .text_color(rgb(t.text_dim))
                            .opacity(0.8)
                            .child(lang.pick(
                                "Retty automatically detects newly started local servers every few seconds.",
                                "在外部终端安装并启动后，Retty 会在几秒内自动发现并接入，无需重启。",
                            )),
                    ),
            )
            .into_any_element()
    }

    fn refresh_from_backend(&mut self, cx: &mut Context<Self>) {
        let prev = std::mem::replace(&mut self.snapshots, self.backend.snapshots());
        self.config.hosts = self.snapshots.iter().map(|h| h.config.clone()).collect();
        self.track_transitions(&prev, cx);
        self.try_restore_last_selection(cx);
        self.ensure_valid_selection();

        // Check completion of any in-flight Git worktree create/delete operation
        let pending_wt_req = match self.worktree_modal.as_ref() {
            Some(WorktreeModalState::Create { request_id, .. }) => *request_id,
            Some(WorktreeModalState::Delete { request_id, .. }) => *request_id,
            None => None,
        };
        if let Some(req_id) = pending_wt_req {
            if let Some(res) = self.backend.take_worktree_op(req_id) {
                if res.ok {
                    self.worktree_modal = None;
                    self.pending_terminal_focus = true;
                } else if let Some(ref mut modal) = self.worktree_modal {
                    match modal {
                        WorktreeModalState::Create { submitting, request_id, error, .. }
                        | WorktreeModalState::Delete { submitting, request_id, error, .. } => {
                            *submitting = false;
                            *request_id = None;
                            *error = res.message;
                        }
                    }
                }
            }
        }

        let font_size = self.config.font_size;
        let font_family = self.config.font_family.clone();
        let theme = self.theme;
        let lang = self.lang();
        let copy_on_select = self.config.copy_on_select;
        let focused = self.focused_block_id.clone();
        for ((_, bid), entity) in &self.terminals {
            let is_focused = focused.as_deref() == Some(bid.as_str());
            entity.update(cx, |tv, cx| {
                tv.sync_appearance(font_size, &font_family, theme, lang, copy_on_select, is_focused);
                cx.notify();
            });
        }
        cx.notify();
    }

    /// Detect newly added, removed, moved, or zoomed sessions/tabs/panes to trigger GPUI animations.
    fn track_transitions(&mut self, prev: &[HostSnapshot], cx: &mut Context<Self>) {
        let mut added_sessions = Vec::new();
        let mut removed_sessions = Vec::new();
        let mut added_windows: Vec<(String, String, String)> = Vec::new();
        let mut removed_tabs = Vec::new();
        let mut added_blocks: Vec<(String, String, String, String)> = Vec::new();
        let mut moved_block_ids: Vec<(String, String)> = Vec::new();
        let mut zoom_changed = false;

        for h in &self.snapshots {
            if h.status != ConnStatus::Online {
                continue;
            }
            let hid = &h.config.id;
            let first_load = !self.seeded_hosts.contains(hid);
            let prev_host = prev.iter().find(|p| p.config.id == *hid);

            if !first_load
                && !self.last_window_active
                && (self.config.notify_on_blocked || self.config.notify_on_done)
            {
                let lang = self.lang();
                for (bid, meta) in &h.blocks {
                    let cur_top = meta.top_status();
                    let cur_state = cur_top.map(|s| s.state.as_str());
                    let prev_state = prev_host
                        .and_then(|ph| ph.blocks.get(bid))
                        .and_then(|pm| pm.top_status())
                        .map(|s| s.state.as_str());
                    if cur_state != prev_state {
                        let should_notify = match cur_state {
                            Some("blocked") => self.config.notify_on_blocked,
                            Some("done") => self.config.notify_on_done,
                            _ => false,
                        };
                        if should_notify {
                            let sess_lbl = h
                                .sessions
                                .iter()
                                .find(|s| s.session_id == meta.session_id)
                                .map(|s| s.label.as_str())
                                .filter(|s| !s.trim().is_empty())
                                .unwrap_or("Default");
                            let title = format!("{} · {}", h.config.label, sess_lbl);
                            let default_msg = if cur_state == Some("blocked") {
                                lang.pick("Agent needs your input", "Agent 等待你的确认")
                            } else {
                                lang.pick("Task completed", "任务已完成")
                            };
                            let detail = cur_top
                                .and_then(|s| s.title.as_deref())
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .unwrap_or(default_msg);
                            let prog = display_program(Some(meta));
                            let body = if prog.is_empty() {
                                detail.to_string()
                            } else {
                                format!("{prog}: {detail}")
                            };
                            let key = format!("{hid}:{bid}:{}", cur_state.unwrap_or(""));
                            crate::notify::send_desktop_notification(&key, &title, &body);
                        }
                    }
                }
            }

            let current_sids: HashSet<String> = h.sessions.iter().map(|s| s.session_id.clone()).collect();
            for s in &h.sessions {
                let key = (hid.clone(), s.session_id.clone());
                if !self.known_sessions.contains(&key) {
                    self.known_sessions.insert(key.clone());
                    if !first_load {
                        added_sessions.push(key);
                    }
                }
            }
            if !first_load {
                if let Some(ph) = prev_host {
                    for old_s in &ph.sessions {
                        if !current_sids.contains(&old_s.session_id) {
                            self.known_sessions.remove(&(hid.clone(), old_s.session_id.clone()));
                            removed_sessions.push(ExitingSession {
                                host_id: hid.clone(),
                                session_id: old_s.session_id.clone(),
                                label: if old_s.label.trim().is_empty() {
                                    "Default".to_string()
                                } else {
                                    old_s.label.clone()
                                },
                            });
                        }
                    }
                }
            }

            let mut current_wids = HashSet::new();
            let mut current_bids = HashSet::new();
            let mut seen_bids_this_pass = HashSet::new();
            for (sid, view) in &h.views {
                let prev_view = prev_host.and_then(|ph| ph.views.get(sid));
                for w in &view.windows {
                    let wkey = (hid.clone(), w.window_id.clone());
                    current_wids.insert(w.window_id.clone());
                    if !self.known_windows.contains(&wkey) {
                        self.known_windows.insert(wkey.clone());
                        if !first_load {
                            added_windows.push((hid.clone(), sid.clone(), w.window_id.clone()));
                        }
                    }
                    // Detect zoom / unzoom changes
                    let prev_z = self.last_zoomed.insert(wkey, w.zoomed_block_id.clone());
                    if !first_load {
                        if let Some(old_z) = prev_z {
                            if old_z != w.zoomed_block_id {
                                zoom_changed = true;
                            }
                        }
                    }
                    for b in w.terminal_blocks() {
                        current_bids.insert(b.block_id.clone());
                        if !seen_bids_this_pass.insert(b.block_id.clone()) {
                            continue;
                        }
                        let bkey = (hid.clone(), b.block_id.clone());
                        match self.known_blocks.get(&bkey) {
                            None => {
                                self.known_blocks.insert(bkey, w.window_id.clone());
                                if !first_load {
                                    added_blocks.push((
                                        hid.clone(),
                                        sid.clone(),
                                        w.window_id.clone(),
                                        b.block_id.clone(),
                                    ));
                                }
                            }
                            Some(old_wid) if old_wid != &w.window_id => {
                                self.known_blocks.insert(bkey.clone(), w.window_id.clone());
                                if !first_load {
                                    moved_block_ids.push(bkey);
                                }
                            }
                            _ => {}
                        }
                    }
                }
                if !first_load {
                    if let Some(pv) = prev_view {
                        for old_w in &pv.windows {
                            if !current_wids.contains(&old_w.window_id) {
                                let old_wkey = (hid.clone(), old_w.window_id.clone());
                                self.known_windows.remove(&old_wkey);
                                self.last_zoomed.remove(&old_wkey);
                                if !self
                                    .exiting_tabs
                                    .iter()
                                    .any(|et| et.host_id == *hid && et.window_id == old_w.window_id)
                                {
                                    let meta = prev_host
                                        .and_then(|ph| representative_block(old_w, &ph.blocks).and_then(|id| ph.blocks.get(&id)));
                                    removed_tabs.push(ExitingTab {
                                        host_id: hid.clone(),
                                        session_id: sid.clone(),
                                        window_id: old_w.window_id.clone(),
                                        title: window_title(old_w, meta),
                                        program: program_name(meta),
                                    });
                                }
                            }
                        }
                    }
                }
            }
            self.closing_blocks
                .retain(|(ch, cb)| ch != hid || current_bids.contains(cb));
            self.seeded_hosts.insert(hid.clone());
        }

        if zoom_changed {
            self.zoom_anim_gen = self.zoom_anim_gen.wrapping_add(1);
        }
        for (hid, bid) in moved_block_ids {
            self.mark_block_moved(hid, bid, cx);
        }
        for key in &added_sessions {
            let key = key.clone();
            self.entering_sessions.insert(key.clone());
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(Duration::from_millis(240)).await;
                let _ = this.update(cx, |v, cx| {
                    v.entering_sessions.remove(&key);
                    cx.notify();
                });
            })
            .detach();
        }
        for ex in removed_sessions {
            let sid = ex.session_id.clone();
            let hid = ex.host_id.clone();
            self.exiting_sessions.push(ex);
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(Duration::from_millis(190)).await;
                let _ = this.update(cx, |v, cx| {
                    v.exiting_sessions.retain(|e| !(e.host_id == hid && e.session_id == sid));
                    cx.notify();
                });
            })
            .detach();
        }
        if let Some(target_hid) = self.pending_focus_new_session.clone() {
            if let Some((hid, sid)) = added_sessions.iter().find(|(h, _)| h == &target_hid).cloned() {
                self.pending_focus_new_session = None;
                self.select_session(hid, sid, cx);
            }
        }
        if let Some((target_hid, target_sid)) = self.pending_focus_new_window.clone() {
            if let Some((_, _, new_wid)) = added_windows
                .iter()
                .find(|(h, s, _)| h == &target_hid && s == &target_sid)
                .cloned()
            {
                self.pending_focus_new_window = None;
                if self.selected_host_id.as_deref() == Some(target_hid.as_str())
                    && self.selected_session_id.as_deref() == Some(target_sid.as_str())
                {
                    self.select_window(new_wid, cx);
                }
            }
        }
        if let Some((target_hid, target_sid)) = self.pending_focus_new_block.clone() {
            if let Some((h, s, w, b)) = added_blocks
                .iter()
                .find(|(h, s, _, _)| h == &target_hid && s == &target_sid)
                .cloned()
            {
                self.pending_focus_new_block = None;
                if self.selected_host_id.as_deref() == Some(h.as_str())
                    && self.selected_session_id.as_deref() == Some(s.as_str())
                {
                    self.focus_pane(h, s, w, b, cx);
                }
            }
        }

        for (hid, _, wid) in added_windows {
            let key = (hid, wid);
            self.entering_windows.insert(key.clone());
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(Duration::from_millis(220)).await;
                let _ = this.update(cx, |v, cx| {
                    v.entering_windows.remove(&key);
                    cx.notify();
                });
            })
            .detach();
        }
        for ex in removed_tabs {
            let hid = ex.host_id.clone();
            let wid = ex.window_id.clone();
            self.exiting_tabs.push(ex);
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(Duration::from_millis(180)).await;
                let _ = this.update(cx, |v, cx| {
                    v.exiting_tabs
                        .retain(|e| !(e.host_id == hid && e.window_id == wid));
                    cx.notify();
                });
            })
            .detach();
        }
        for (hid, _, _, bid) in added_blocks {
            let key = (hid, bid);
            self.entering_blocks.insert(key.clone());
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(Duration::from_millis(240)).await;
                let _ = this.update(cx, |v, cx| {
                    v.entering_blocks.remove(&key);
                    cx.notify();
                });
            })
            .detach();
        }
    }

    fn mark_block_moved(&mut self, host_id: String, block_id: String, cx: &mut Context<Self>) {
        self.move_anim_seq = self.move_anim_seq.wrapping_add(1);
        let seq = self.move_anim_seq;
        let key = (host_id, block_id);
        self.moved_blocks.insert(key.clone(), seq);
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(240)).await;
            let _ = this.update(cx, |v, _| {
                if v.moved_blocks.get(&key).copied() == Some(seq) {
                    v.moved_blocks.remove(&key);
                }
            });
        })
        .detach();
    }

    /// Animate a pane fading/shrinking out smoothly for 130ms before sending CloseBlock to Rex.
    /// Keeps the pane hidden in `closing_blocks` until the backend actually removes it from the
    /// snapshot (avoiding a 1-frame full-opacity flash on floating/tiled panes while awaiting RPC).
    fn close_block_animated(&mut self, host_id: String, session_id: String, block_id: String, cx: &mut Context<Self>) {
        let key = (host_id.clone(), block_id.clone());
        if !self.closing_blocks.insert(key.clone()) {
            return;
        }
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(130)).await;
            let _ = this.update(cx, |v, _| {
                v.backend.send(HostCommand::CloseBlock {
                    host_id,
                    session_id,
                    block_id,
                });
            });
            // Safety fallback: only unhide if the server failed to close the pane after 2.5s.
            cx.background_executor().timer(Duration::from_millis(2500)).await;
            let _ = this.update(cx, |v, cx| {
                if v.closing_blocks.remove(&key) {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Animate a tab shrinking out smoothly as CloseWindow is sent to Rex.
    fn close_window_animated(
        &mut self,
        host_id: String,
        session_id: String,
        window_id: String,
        title: String,
        program: String,
        cx: &mut Context<Self>,
    ) {
        if !self
            .exiting_tabs
            .iter()
            .any(|e| e.host_id == host_id && e.window_id == window_id)
        {
            self.exiting_tabs.push(ExitingTab {
                host_id: host_id.clone(),
                session_id: session_id.clone(),
                window_id: window_id.clone(),
                title,
                program,
            });
            let hid = host_id.clone();
            let wid = window_id.clone();
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(Duration::from_millis(170)).await;
                let _ = this.update(cx, |v, cx| {
                    v.exiting_tabs
                        .retain(|e| !(e.host_id == hid && e.window_id == wid));
                    cx.notify();
                });
            })
            .detach();
        }
        self.backend.send(HostCommand::CloseWindow {
            host_id,
            session_id,
            window_id,
        });
        cx.notify();
    }

    fn record_selection_memory(&mut self) {
        if let (Some(hid), Some(sid), Some(wid)) = (
            self.selected_host_id.clone(),
            self.selected_session_id.clone(),
            self.selected_window_id.clone(),
        ) {
            self.session_selected_window
                .insert((hid.clone(), sid.clone()), wid.clone());
            if let Some(bid) = self.focused_block_id.clone() {
                self.window_focused_block.insert((hid, sid, wid), bid);
            }
        }
    }

    fn persist_last_selection(&mut self) {
        self.record_selection_memory();
        if self.config.last_host_id == self.selected_host_id
            && self.config.last_session_id == self.selected_session_id
            && self.config.last_window_id == self.selected_window_id
            && self.config.last_block_id == self.focused_block_id
        {
            return;
        }
        self.config.last_host_id = self.selected_host_id.clone();
        self.config.last_session_id = self.selected_session_id.clone();
        self.config.last_window_id = self.selected_window_id.clone();
        self.config.last_block_id = self.focused_block_id.clone();
        // Reload latest disk config before writing so host edits from Backend::persist_hosts aren't clobbered.
        let mut disk = AppConfig::load();
        disk.last_host_id = self.config.last_host_id.clone();
        disk.last_session_id = self.config.last_session_id.clone();
        disk.last_window_id = self.config.last_window_id.clone();
        disk.last_block_id = self.config.last_block_id.clone();
        let _ = disk.save();
    }

    fn try_restore_last_selection(&mut self, cx: &mut Context<Self>) {
        let Some(target) = self.pending_restore.clone() else {
            return;
        };
        let Some(host) = self.snapshots.iter().find(|h| h.config.id == target.host_id) else {
            // Host no longer exists in config
            self.pending_restore = None;
            return;
        };
        if host.status != ConnStatus::Online {
            // Still connecting (or temporarily offline): wait for it to come online without clobbering config.
            return;
        }
        if !host.sessions.iter().any(|s| s.session_id == target.session_id) {
            // Saved session was closed while Retty wasn't running
            self.pending_restore = None;
            return;
        }
        let Some(view) = host.views.get(&target.session_id) else {
            // Session list arrived, wait for its SessionView snapshot to arrive right after
            return;
        };

        let chosen_win = target
            .window_id
            .as_deref()
            .and_then(|wid| {
                view.windows
                    .iter()
                    .enumerate()
                    .find(|(_, w)| w.window_id == wid)
            })
            .or_else(|| {
                view.active_window_id.as_deref().and_then(|aid| {
                    view.windows
                        .iter()
                        .enumerate()
                        .find(|(_, w)| w.window_id == aid)
                })
            })
            .or_else(|| view.windows.first().map(|w| (0, w)));

        let (win_idx, wid, bid) = if let Some((idx, w)) = chosen_win {
            let block = target
                .block_id
                .as_deref()
                .filter(|b| w.terminal_blocks().iter().any(|tb| tb.block_id == *b))
                .map(String::from)
                .or_else(|| representative_block(w, &host.blocks));
            (Some(idx), Some(w.window_id.clone()), block)
        } else {
            (None, None, None)
        };

        self.selected_host_id = Some(target.host_id.clone());
        self.selected_session_id = Some(target.session_id.clone());
        self.selected_window_id = wid.clone();
        self.focused_block_id = bid;
        self.pending_terminal_focus = true;
        self.pending_restore = None;
        if let Some(idx) = win_idx {
            self.tab_scroll_handle.scroll_to_item(idx);
        }
        self.invalidate_window_terminal_sizes(
            &target.host_id,
            &target.session_id,
            wid.as_deref(),
            cx,
        );
        self.own_active_window_blocks();
        self.persist_last_selection();
    }

    fn own_active_window_blocks(&self) {
        let (Some(hid), Some(sid)) = (
            self.selected_host_id.as_deref(),
            self.selected_session_id.as_deref(),
        ) else {
            return;
        };
        let Some(host) = self.snapshots.iter().find(|h| h.config.id == hid) else {
            return;
        };
        let Some(view) = host.views.get(sid) else {
            return;
        };
        let active_win = self
            .selected_window_id
            .as_deref()
            .and_then(|wid| view.windows.iter().find(|w| w.window_id == wid))
            .or_else(|| view.windows.first());
        if let Some(win) = active_win {
            for blk in win.terminal_blocks() {
                self.backend.mark_seen(hid, &blk.block_id);
                self.backend.send(HostCommand::OwnBlock {
                    host_id: hid.to_string(),
                    session_id: sid.to_string(),
                    block_id: blk.block_id.clone(),
                });
            }
        }
    }

    fn ensure_valid_selection(&mut self) {
        let valid = self.selected_host_id.as_deref().and_then(|hid| {
            let h = self.snapshots.iter().find(|h| h.config.id == hid)?;
            let sid = self.selected_session_id.as_deref()?;
            if h.sessions.iter().any(|s| s.session_id == sid) {
                Some((h, sid.to_string()))
            } else {
                None
            }
        });

        if let Some((host, sid)) = valid {
            let hid = host.config.id.clone();
            if let Some(v) = host.views.get(&sid) {
                let win_valid = self
                    .selected_window_id
                    .as_deref()
                    .map(|wid| v.windows.iter().any(|w| w.window_id == wid))
                    .unwrap_or(false);
                if !win_valid {
                    let remembered_wid = self
                        .session_selected_window
                        .get(&(hid.clone(), sid.clone()))
                        .map(String::as_str);
                    let active_win = remembered_wid
                        .and_then(|rwid| v.windows.iter().find(|w| w.window_id == rwid))
                        .or_else(|| {
                            v.active_window_id
                                .as_deref()
                                .and_then(|aid| v.windows.iter().find(|w| w.window_id == aid))
                        })
                        .or_else(|| v.windows.first());
                    let chosen_wid = active_win.map(|w| w.window_id.clone());
                    let chosen_bid = active_win.and_then(|w| {
                        let rbid = self
                            .window_focused_block
                            .get(&(hid.clone(), sid.clone(), w.window_id.clone()))
                            .map(String::as_str);
                        rbid.filter(|b| w.terminal_blocks().iter().any(|tb| tb.block_id == *b))
                            .map(String::from)
                            .or_else(|| {
                                w.focused_block_id
                                    .as_deref()
                                    .filter(|b| w.terminal_blocks().iter().any(|tb| tb.block_id == *b))
                                    .map(String::from)
                            })
                            .or_else(|| representative_block(w, &host.blocks))
                    });
                    self.selected_window_id = chosen_wid;
                    self.focused_block_id = chosen_bid;
                    self.pending_terminal_focus = true;
                } else if let Some(wid) = self.selected_window_id.as_deref() {
                    if let Some(w) = v.windows.iter().find(|w| w.window_id == wid) {
                        let block_valid = self
                            .focused_block_id
                            .as_deref()
                            .map(|bid| w.terminal_blocks().iter().any(|b| b.block_id == bid))
                            .unwrap_or(false);
                        if !block_valid {
                            let rbid = self
                                .window_focused_block
                                .get(&(hid.clone(), sid.clone(), wid.to_string()))
                                .map(String::as_str);
                            self.focused_block_id = rbid
                                .filter(|b| w.terminal_blocks().iter().any(|tb| tb.block_id == *b))
                                .map(String::from)
                                .or_else(|| {
                                    w.focused_block_id
                                        .as_deref()
                                        .filter(|b| w.terminal_blocks().iter().any(|tb| tb.block_id == *b))
                                        .map(String::from)
                                })
                                .or_else(|| representative_block(w, &host.blocks));
                            self.pending_terminal_focus = true;
                        }
                    }
                }
            }
            self.record_selection_memory();
            return;
        }

        // Prefer another session on the same host before jumping to a different host.
        let preferred_host = self.selected_host_id.clone();
        let host_iter = self
            .snapshots
            .iter()
            .filter(|h| preferred_host.as_deref() == Some(h.config.id.as_str()))
            .chain(
                self.snapshots
                    .iter()
                    .filter(|h| preferred_host.as_deref() != Some(h.config.id.as_str())),
            );
        for h in host_iter {
            if let Some(s) = h.sessions.first() {
                let hid = h.config.id.clone();
                let sid = s.session_id.clone();
                let remembered_wid = self
                    .session_selected_window
                    .get(&(hid.clone(), sid.clone()))
                    .map(String::as_str);
                let view = h.views.get(&sid);
                let active_win = view.and_then(|v| {
                    remembered_wid
                        .and_then(|rwid| v.windows.iter().find(|w| w.window_id == rwid))
                        .or_else(|| {
                            v.active_window_id
                                .as_deref()
                                .and_then(|aid| v.windows.iter().find(|w| w.window_id == aid))
                        })
                        .or_else(|| v.windows.first())
                });
                let wid = active_win.map(|w| w.window_id.clone());
                let bid = active_win.and_then(|w| {
                    let rbid = self
                        .window_focused_block
                        .get(&(hid.clone(), sid.clone(), w.window_id.clone()))
                        .map(String::as_str);
                    rbid.filter(|b| w.terminal_blocks().iter().any(|tb| tb.block_id == *b))
                        .map(String::from)
                        .or_else(|| {
                            w.focused_block_id
                                .as_deref()
                                .filter(|b| w.terminal_blocks().iter().any(|tb| tb.block_id == *b))
                                .map(String::from)
                        })
                        .or_else(|| representative_block(w, &h.blocks))
                });
                self.selected_host_id = Some(hid);
                self.selected_session_id = Some(sid);
                self.selected_window_id = wid;
                self.focused_block_id = bid;
                self.pending_terminal_focus = true;
                self.record_selection_memory();
                self.own_active_window_blocks();
                return;
            }
        }
        self.selected_session_id = None;
        self.selected_window_id = None;
        self.focused_block_id = None;
    }

    fn invalidate_window_terminal_sizes(
        &mut self,
        host_id: &str,
        session_id: &str,
        window_id: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        let block_ids: Vec<String> = self
            .snapshots
            .iter()
            .find(|h| h.config.id == host_id)
            .and_then(|h| h.views.get(session_id))
            .and_then(|v| {
                window_id
                    .and_then(|wid| v.windows.iter().find(|w| w.window_id == wid))
                    .or_else(|| v.windows.first())
            })
            .map(|w| {
                w.terminal_blocks()
                    .into_iter()
                    .map(|b| b.block_id.clone())
                    .collect()
            })
            .unwrap_or_default();
        for bid in block_ids {
            if let Some(term) = self.terminals.get(&(host_id.to_string(), bid)) {
                term.update(cx, |tv, cx| {
                    tv.invalidate_size();
                    cx.notify();
                });
            }
        }
    }

    fn select_session(&mut self, host_id: String, session_id: String, cx: &mut Context<Self>) {
        self.hovered_pane_wt_menu = None;
        self.record_selection_memory();
        self.pending_restore = None;
        self.selected_host_id = Some(host_id.clone());
        self.selected_session_id = Some(session_id.clone());
        let mut target_wid = None;
        let mut target_bid = None;
        let mut target_win_idx = None;
        let remembered_wid = self
            .session_selected_window
            .get(&(host_id.clone(), session_id.clone()))
            .cloned();
        if let Some(h) = self.snapshots.iter().find(|h| h.config.id == host_id) {
            let active_win = h.views.get(&session_id).and_then(|v| {
                remembered_wid
                    .as_deref()
                    .and_then(|rwid| v.windows.iter().enumerate().find(|(_, w)| w.window_id == rwid))
                    .or_else(|| {
                        v.active_window_id
                            .as_deref()
                            .and_then(|aid| v.windows.iter().enumerate().find(|(_, w)| w.window_id == aid))
                    })
                    .or_else(|| v.windows.first().map(|w| (0, w)))
            });
            if let Some((idx, win)) = active_win {
                let wid = win.window_id.clone();
                let remembered_bid = self
                    .window_focused_block
                    .get(&(host_id.clone(), session_id.clone(), wid.clone()))
                    .map(String::as_str);
                let bid = remembered_bid
                    .filter(|b| win.terminal_blocks().iter().any(|tb| tb.block_id == *b))
                    .map(String::from)
                    .or_else(|| {
                        win.focused_block_id
                            .as_deref()
                            .filter(|b| win.terminal_blocks().iter().any(|tb| tb.block_id == *b))
                            .map(String::from)
                    })
                    .or_else(|| representative_block(win, &h.blocks));
                target_win_idx = Some(idx);
                target_wid = Some(wid);
                target_bid = bid;
                for blk in win.terminal_blocks() {
                    self.backend.mark_seen(&host_id, &blk.block_id);
                    self.backend.send(HostCommand::OwnBlock {
                        host_id: host_id.clone(),
                        session_id: session_id.clone(),
                        block_id: blk.block_id.clone(),
                    });
                }
            }
        }
        self.selected_window_id = target_wid.clone();
        self.focused_block_id = target_bid.clone();
        if let Some(idx) = target_win_idx {
            self.tab_scroll_handle.scroll_to_item(idx);
        }
        if let Some(ref bid) = target_bid {
            self.backend.send(HostCommand::FocusBlock {
                host_id: host_id.clone(),
                session_id: session_id.clone(),
                block_id: bid.clone(),
            });
        } else if let Some(ref wid) = target_wid {
            self.backend.send(HostCommand::FocusWindow {
                host_id: host_id.clone(),
                session_id: session_id.clone(),
                window_id: wid.clone(),
            });
        }
        self.pending_terminal_focus = true;
        self.persist_last_selection();
        self.invalidate_window_terminal_sizes(&host_id, &session_id, target_wid.as_deref(), cx);
        cx.notify();
    }

    fn select_window(&mut self, window_id: String, cx: &mut Context<Self>) {
        self.record_selection_memory();
        self.pending_restore = None;
        self.selected_window_id = Some(window_id.clone());
        self.pending_terminal_focus = true;
        if let (Some(hid), Some(sid)) = (self.selected_host_id.clone(), self.selected_session_id.clone()) {
            let remembered_bid = self
                .window_focused_block
                .get(&(hid.clone(), sid.clone(), window_id.clone()))
                .cloned();
            let mut chosen_bid = None;
            if let Some(h) = self.snapshots.iter().find(|h| h.config.id == hid) {
                if let Some(v) = h.views.get(&sid) {
                    if let Some((idx, win)) = v
                        .windows
                        .iter()
                        .enumerate()
                        .find(|(_, w)| w.window_id == window_id)
                    {
                        self.tab_scroll_handle.scroll_to_item(idx);
                        let bid = remembered_bid
                            .as_deref()
                            .filter(|b| win.terminal_blocks().iter().any(|tb| tb.block_id == *b))
                            .map(String::from)
                            .or_else(|| {
                                win.focused_block_id
                                    .as_deref()
                                    .filter(|b| win.terminal_blocks().iter().any(|tb| tb.block_id == *b))
                                    .map(String::from)
                            })
                            .or_else(|| representative_block(win, &h.blocks));
                        chosen_bid = bid.clone();
                        self.focused_block_id = bid;
                        for blk in win.terminal_blocks() {
                            self.backend.mark_seen(&hid, &blk.block_id);
                            self.backend.send(HostCommand::OwnBlock {
                                host_id: hid.clone(),
                                session_id: sid.clone(),
                                block_id: blk.block_id.clone(),
                            });
                        }
                    }
                }
            }
            if let Some(ref bid) = chosen_bid {
                self.backend.send(HostCommand::FocusBlock {
                    host_id: hid.clone(),
                    session_id: sid.clone(),
                    block_id: bid.clone(),
                });
            } else {
                self.backend.send(HostCommand::FocusWindow {
                    host_id: hid.clone(),
                    session_id: sid.clone(),
                    window_id: window_id.clone(),
                });
            }
            self.persist_last_selection();
            self.invalidate_window_terminal_sizes(&hid, &sid, Some(&window_id), cx);
        }
        cx.notify();
    }

    fn navigate_pane_cycle(&mut self, forward: bool, cx: &mut Context<Self>) {
        let (Some(hid), Some(sid)) = (
            self.selected_host_id.clone(),
            self.selected_session_id.clone(),
        ) else {
            return;
        };
        let active_win = self
            .snapshots
            .iter()
            .find(|h| h.config.id == hid)
            .and_then(|h| h.views.get(&sid))
            .and_then(|v| {
                self.selected_window_id
                    .as_deref()
                    .and_then(|wid| v.windows.iter().find(|w| w.window_id == wid))
                    .or_else(|| v.windows.first())
            })
            .cloned();
        let Some(win) = active_win else {
            return;
        };
        let cur_bid = self
            .focused_block_id
            .as_deref()
            .or(win.focused_block_id.as_deref());
        if let Some(target_bid) = cycle_window_pane(&win, cur_bid, forward) {
            if let Some(zoomed) = win.zoomed_block_id.as_deref() {
                if zoomed != target_bid {
                    self.backend.send(HostCommand::ZoomBlock {
                        host_id: hid.clone(),
                        session_id: sid.clone(),
                        block_id: zoomed.to_string(),
                    });
                }
            }
            self.focus_pane(hid, sid, win.window_id, target_bid, cx);
        }
    }

    fn navigate_pane_direction(&mut self, dir: PaneFocusDirection, cx: &mut Context<Self>) {
        let (Some(hid), Some(sid)) = (
            self.selected_host_id.clone(),
            self.selected_session_id.clone(),
        ) else {
            return;
        };
        let active_win = self
            .snapshots
            .iter()
            .find(|h| h.config.id == hid)
            .and_then(|h| h.views.get(&sid))
            .and_then(|v| {
                self.selected_window_id
                    .as_deref()
                    .and_then(|wid| v.windows.iter().find(|w| w.window_id == wid))
                    .or_else(|| v.windows.first())
            })
            .cloned();
        let Some(win) = active_win else {
            return;
        };
        let Some(cur_bid) = self
            .focused_block_id
            .as_deref()
            .or(win.focused_block_id.as_deref())
        else {
            return;
        };
        if let Some(target_bid) = find_pane_in_direction(&win, cur_bid, dir) {
            if let Some(zoomed) = win.zoomed_block_id.as_deref() {
                if zoomed != target_bid {
                    self.backend.send(HostCommand::ZoomBlock {
                        host_id: hid.clone(),
                        session_id: sid.clone(),
                        block_id: zoomed.to_string(),
                    });
                }
            }
            self.focus_pane(hid, sid, win.window_id, target_bid, cx);
        }
    }

    fn focus_pane(&mut self, host_id: String, session_id: String, window_id: String, block_id: String, cx: &mut Context<Self>) {
        self.hovered_pane_wt_menu = None;
        self.pending_restore = None;
        self.selected_host_id = Some(host_id.clone());
        self.selected_session_id = Some(session_id.clone());
        self.selected_window_id = Some(window_id.clone());
        self.focused_block_id = Some(block_id.clone());
        self.pending_terminal_focus = true;
        if let Some(idx) = self
            .snapshots
            .iter()
            .find(|h| h.config.id == host_id)
            .and_then(|h| h.views.get(&session_id))
            .and_then(|v| v.windows.iter().position(|w| w.window_id == window_id))
        {
            self.tab_scroll_handle.scroll_to_item(idx);
        }
        self.persist_last_selection();
        self.backend.mark_seen(&host_id, &block_id);
        self.backend.send(HostCommand::FocusBlock {
            host_id: host_id.clone(),
            session_id: session_id.clone(),
            block_id: block_id.clone(),
        });
        self.backend.send(HostCommand::OwnBlock {
            host_id: host_id.clone(),
            session_id,
            block_id: block_id.clone(),
        });
        if let Some(term) = self.terminals.get(&(host_id, block_id)) {
            term.update(cx, |tv, cx| {
                tv.invalidate_size();
                cx.notify();
            });
        }
        cx.notify();
    }

    fn toggle_sidebar(&mut self, cx: &mut Context<Self>) {
        self.sidebar_open = !self.sidebar_open;
        self.sidebar_anim_gen = self.sidebar_anim_gen.wrapping_add(1);
        self.config.sidebar_open = self.sidebar_open;
        let _ = self.config.save();
        cx.notify();
    }

    fn apply_resolved_theme(&mut self, cx: &mut Context<Self>) {
        let resolved = Theme::resolve(
            &self.config.appearance,
            &self.config.light_theme,
            &self.config.dark_theme,
            self.system_dark,
        );
        self.theme = resolved;
        self.sidebar_filter_input.update(cx, |inp, cx| {
            inp.theme = resolved;
            cx.notify();
        });
        self.update_proxy_input.update(cx, |inp, cx| {
            inp.theme = resolved;
            cx.notify();
        });
        if let Some(ref dlg) = self.rename_dialog {
            dlg.input.update(cx, |inp, cx| {
                inp.theme = resolved;
                cx.notify();
            });
        }
        if let Some(ref s) = self.terminal_search {
            s.input.update(cx, |inp, cx| {
                inp.theme = resolved;
                cx.notify();
            });
        }
        if let Some(WorktreeModalState::Create {
            ref branch_input,
            ref path_input,
            ..
        }) = self.worktree_modal
        {
            for inp in [branch_input, path_input] {
                inp.update(cx, |v, cx| {
                    v.theme = resolved;
                    cx.notify();
                });
            }
        }
        if let Some(ref form) = self.host_form {
            for inp in [&form.label, &form.address, &form.password] {
                inp.update(cx, |v, cx| {
                    v.theme = resolved;
                    cx.notify();
                });
            }
            for hop in &form.hops {
                hop.host.update(cx, |v, cx| {
                    v.theme = resolved;
                    cx.notify();
                });
                hop.password.update(cx, |v, cx| {
                    v.theme = resolved;
                    cx.notify();
                });
            }
        }
        self.backend.set_terminal_theme(resolved.terminal_spec());
        self.own_active_window_blocks();
        self.refresh_from_backend(cx);
    }

    fn select_appearance(&mut self, mode: &str, cx: &mut Context<Self>) {
        self.config.appearance = mode.to_string();
        let _ = self.config.save();
        self.apply_resolved_theme(cx);
    }

    fn select_light_theme(&mut self, theme: Theme, cx: &mut Context<Self>) {
        self.config.light_theme = theme.id.to_string();
        let _ = self.config.save();
        self.apply_resolved_theme(cx);
    }

    fn select_dark_theme(&mut self, theme: Theme, cx: &mut Context<Self>) {
        self.config.dark_theme = theme.id.to_string();
        let _ = self.config.save();
        self.apply_resolved_theme(cx);
    }

    fn lang(&self) -> Lang {
        Lang::resolve(&self.config.language)
    }

    fn shortcut_hint(&self, action: AppAction) -> Option<String> {
        self.config
            .shortcut_for(action)
            .map(|sc| sc.display_caps().join(""))
    }

    fn select_language(&mut self, lang_code: &str, cx: &mut Context<Self>) {
        self.config.language = lang_code.to_string();
        let _ = self.config.save();
        self.sync_sidebar_filter_placeholder(cx);
        menu::apply_menus(self.lang(), cx);
        self.refresh_from_backend(cx);
    }

    fn sync_sidebar_filter_placeholder(&mut self, cx: &mut Context<Self>) {
        let lang = self.lang();
        let placeholder: SharedString = match self.pinned_sidebar_panel {
            Some(PinnedSidebarPanel::Waiting) => lang.pick("Filter activity", "过滤状态").into(),
            Some(PinnedSidebarPanel::Git) => lang.pick("Filter repos", "过滤工程").into(),
            None => lang.pick("Filter", "过滤").into(),
        };
        self.sidebar_filter_input.update(cx, |inp, cx| {
            inp.placeholder = placeholder;
            cx.notify();
        });
    }

    fn pin_sidebar_panel(
        &mut self,
        panel: PinnedSidebarPanel,
        initial_query: String,
        cx: &mut Context<Self>,
    ) {
        self.pinned_sidebar_panel = Some(panel);
        self.waiting_open = false;
        self.git_popover_open = false;
        self.hovered_pane_wt_menu = None;
        if !self.sidebar_open {
            self.sidebar_open = true;
            self.sidebar_anim_gen = self.sidebar_anim_gen.wrapping_add(1);
            self.config.sidebar_open = true;
            let _ = self.config.save();
        }
        if !initial_query.trim().is_empty() {
            self.sidebar_filter_query = initial_query.clone();
            self.sidebar_filter_input
                .update(cx, |inp, cx| inp.set_text(initial_query, cx));
        }
        self.sync_sidebar_filter_placeholder(cx);
        if panel == PinnedSidebarPanel::Git {
            self.refresh_active_pane_worktrees();
        }
        cx.notify();
    }

    fn unpin_sidebar_panel(&mut self, cx: &mut Context<Self>) {
        if self.pinned_sidebar_panel.take().is_some() {
            self.sync_sidebar_filter_placeholder(cx);
            cx.notify();
        }
    }

    fn refresh_active_pane_worktrees(&self) {
        if let (Some(hid), Some(bid)) = (
            self.selected_host_id.as_deref(),
            self.focused_block_id.as_deref(),
        ) {
            if let Some(pwd) = self
                .snapshots
                .iter()
                .find(|h| h.config.id == hid)
                .and_then(|h| h.blocks.get(bid))
                .and_then(|m| m.pwd.clone())
            {
                self.backend.send(HostCommand::RefreshWorktrees {
                    host_id: hid.to_string(),
                    cwd: pwd,
                });
            }
        }
    }

    fn clear_sidebar_filter(&mut self, cx: &mut Context<Self>) {
        self.sidebar_filter_query.clear();
        self.sidebar_filter_input
            .update(cx, |inp, cx| inp.set_text(String::new(), cx));
        cx.notify();
    }

    fn expand_host(&mut self, host_id: String, cx: &mut Context<Self>) {
        let was_hidden = self.collapsed_hosts.remove(&host_id) | self.collapsing_hosts.remove(&host_id);
        if was_hidden {
            let gen = self.host_expand_gen.entry(host_id).or_insert(0);
            *gen = gen.wrapping_add(1);
            cx.notify();
        }
    }

    fn toggle_host_collapsed(&mut self, host_id: String, cx: &mut Context<Self>) {
        if self.collapsed_hosts.contains(&host_id) || self.collapsing_hosts.contains(&host_id) {
            self.expand_host(host_id, cx);
        } else {
            self.collapsing_hosts.insert(host_id.clone());
            cx.notify();
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(Duration::from_millis(190)).await;
                let _ = this.update(cx, |v, cx| {
                    if v.collapsing_hosts.remove(&host_id) {
                        v.collapsed_hosts.insert(host_id);
                        cx.notify();
                    }
                });
            })
            .detach();
        }
    }

    fn open_about_modal(&mut self, cx: &mut Context<Self>) {
        self.context_menu = None;
        self.waiting_open = false;
        self.git_popover_open = false;
        self.action_menu_open = false;
        self.settings_open = None;
        self.add_host_popup = None;
        self.rename_dialog = None;
        self.about_open = true;
        cx.notify();
    }

    fn open_check_for_updates(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.about_open = false;
        self.context_menu = None;
        self.open_settings(SettingsTab::General, window, cx);
        self.check_for_updates(false, cx);
    }

    fn render_dino_menu_button(
        &self,
        id: &'static str,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let t = self.theme;
        let lang = self.lang();
        let menu_open = matches!(
            self.context_menu.as_ref().map(|m| &m.kind),
            Some(ContextMenuKind::AppMenu)
        );
        let has_update = matches!(self.update_status, UpdateStatus::Available(_));
        div()
            .id(id)
            .relative()
            .w(px(26.0))
            .h(px(26.0))
            .rounded(px(7.0))
            .flex()
            .items_center()
            .justify_center()
            .when(menu_open, |el| el.bg(rgb(t.sidebar_active)))
            .cursor_pointer()
            .hover(move |s| s.bg(rgb(t.sidebar_hover)))
            .tooltip(hover_tooltip(lang.pick("Retty Menu", "Retty 菜单"), None, t))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(|this, _, _, cx| {
                if matches!(
                    this.context_menu.as_ref().map(|m| &m.kind),
                    Some(ContextMenuKind::AppMenu)
                ) {
                    this.context_menu = None;
                    cx.notify();
                } else {
                    this.open_context_menu(
                        point(px(10.0), px(40.0)),
                        ContextMenuKind::AppMenu,
                        cx,
                    );
                }
            }))
            .child(retty_dino_icon(20.0))
            .when(has_update, |el| {
                el.child(
                    div()
                        .absolute()
                        .top(px(2.5))
                        .right(px(2.5))
                        .w(px(5.5))
                        .h(px(5.5))
                        .rounded(px(999.0))
                        .bg(rgb(t.accent)),
                )
            })
    }

    fn open_context_menu(&mut self, position: Point<Pixels>, kind: ContextMenuKind, cx: &mut Context<Self>) {
        self.hovered_pane_wt_menu = None;
        self.waiting_open = false;
        self.git_popover_open = false;
        self.action_menu_open = false;
        self.context_menu = Some(ContextMenuState { position, kind });
        cx.notify();
    }

    #[allow(clippy::too_many_arguments)]
    fn hover_pane_wt_trigger(
        &mut self,
        host_id: String,
        session_id: String,
        block_id: String,
        repo_root: String,
        active_wt_norm: String,
        anchor: Point<Pixels>,
        hovered: bool,
        cx: &mut Context<Self>,
    ) {
        if self.context_menu.is_some()
            || self.worktree_modal.is_some()
            || self.rename_dialog.is_some()
            || self.settings_open.is_some()
            || self.about_open
            || self.action_menu_open
            || self.waiting_open
            || self.git_popover_open
            || self.floating_drag.is_some()
            || self.split_drag.is_some()
        {
            return;
        }
        if hovered {
            self.pane_wt_hover_seq = self.pane_wt_hover_seq.wrapping_add(1);
            let gen = self.pane_wt_hover_seq;
            if let Some(ref mut st) = self.hovered_pane_wt_menu {
                if st.host_id == host_id && st.block_id == block_id && st.repo_root == repo_root {
                    st.over_trigger = true;
                    st.active_wt_norm = active_wt_norm;
                    st.anchor = anchor;
                    st.close_gen = gen;
                    cx.notify();
                    return;
                }
            }
            self.hovered_pane_wt_menu = Some(PaneWorktreeHoverState {
                host_id,
                session_id,
                block_id,
                repo_root,
                active_wt_norm,
                anchor,
                over_trigger: true,
                over_menu: false,
                close_gen: gen,
            });
            cx.notify();
        } else if let Some(ref mut st) = self.hovered_pane_wt_menu {
            if st.host_id == host_id && st.block_id == block_id && st.repo_root == repo_root {
                st.over_trigger = false;
                if !st.over_menu {
                    self.pane_wt_hover_seq = self.pane_wt_hover_seq.wrapping_add(1);
                    let gen = self.pane_wt_hover_seq;
                    st.close_gen = gen;
                    self.schedule_close_pane_wt_menu(gen, cx);
                }
            }
        }
    }

    fn hover_pane_wt_menu(&mut self, hovered: bool, cx: &mut Context<Self>) {
        if let Some(ref mut st) = self.hovered_pane_wt_menu {
            st.over_menu = hovered;
            self.pane_wt_hover_seq = self.pane_wt_hover_seq.wrapping_add(1);
            let gen = self.pane_wt_hover_seq;
            st.close_gen = gen;
            if !hovered && !st.over_trigger {
                self.schedule_close_pane_wt_menu(gen, cx);
            }
        }
    }

    fn copy_pane_path(
        &mut self,
        host_id: &str,
        block_id: &str,
        path: String,
        cx: &mut Context<Self>,
    ) {
        if path.trim().is_empty() {
            return;
        }
        cx.write_to_clipboard(ClipboardItem::new_string(path));
        self.copied_pane_path_gen = self.copied_pane_path_gen.wrapping_add(1);
        let expected = self.copied_pane_path_gen;
        self.copied_pane_path = Some((host_id.to_string(), block_id.to_string()));
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(1300))
                .await;
            let _ = this.update(cx, |v, cx| {
                if v.copied_pane_path_gen == expected {
                    v.copied_pane_path = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn copy_focused_pane_path(&mut self, cx: &mut Context<Self>) {
        let Some(hid) = self.selected_host_id.clone() else {
            return;
        };
        let Some(bid) = self.focused_block_id.clone() else {
            return;
        };
        let Some(host) = self.snapshots.iter().find(|h| h.config.id == hid) else {
            return;
        };
        let meta = host.blocks.get(&bid);
        let raw_path = meta
            .and_then(|m| m.pwd.as_deref())
            .and_then(crate::state::host::normalize_pwd_path)
            .or_else(|| split_block_title_parts(None, meta).1);
        if let Some(path) = raw_path {
            self.copy_pane_path(&hid, &bid, path, cx);
        }
    }

    fn schedule_close_pane_wt_menu(&self, expected_gen: u64, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(240))
                .await;
            let _ = this.update(cx, |v, cx| {
                if let Some(ref st) = v.hovered_pane_wt_menu {
                    if !st.over_trigger && !st.over_menu && st.close_gen == expected_gen {
                        v.hovered_pane_wt_menu = None;
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    fn open_rename_dialog(
        &mut self,
        target: RenameTarget,
        initial: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.context_menu = None;
        self.waiting_open = false;
        self.git_popover_open = false;
        self.action_menu_open = false;
        let lang = self.lang();
        let placeholder: SharedString = match target {
            RenameTarget::Session { .. } => lang.pick("Session name (empty = default)", "会话名称（留空恢复默认）").into(),
            RenameTarget::Window { .. } => lang.pick("Tab name (empty = auto)", "标签页名称（留空恢复自动）").into(),
            RenameTarget::Block { .. } => lang.pick("Pane name (empty = auto)", "窗格名称（留空恢复自动）").into(),
        };
        let theme = self.theme;
        let workspace = cx.entity().downgrade();
        let ws_cancel = workspace.clone();
        let target_submit = target.clone();
        let input_entity = cx.new(|cx| {
            let mut inp = TextInputView::new_input(
                "rename-input-box",
                initial,
                placeholder,
                theme,
                true,
                cx,
            );
            inp.height = 34.0;
            inp.font_size = 13.0;
            inp.on_submit = Some(Box::new(move |val, _w, cx| {
                if let Some(ws) = workspace.upgrade() {
                    let tgt = target_submit.clone();
                    ws.update(cx, |this, cx| {
                        this.commit_rename(tgt, val, cx);
                    });
                }
            }));
            inp.on_cancel = Some(Box::new(move |_w, cx| {
                if let Some(ws) = ws_cancel.upgrade() {
                    ws.update(cx, |this, cx| {
                        this.rename_dialog = None;
                        cx.notify();
                    });
                }
            }));
            inp
        });
        let focus = input_entity.read(cx).focus_handle.clone();
        self.rename_dialog = Some(RenameDialogState {
            target,
            input: input_entity,
        });
        window.focus(&focus, cx);
        cx.notify();
    }

    fn commit_rename(&mut self, target: RenameTarget, label: String, cx: &mut Context<Self>) {
        self.rename_dialog = None;
        match target {
            RenameTarget::Session { host_id, session_id } => {
                self.backend.send(HostCommand::RenameSession {
                    host_id,
                    session_id,
                    label,
                });
            }
            RenameTarget::Window { host_id, session_id, window_id } => {
                self.backend.send(HostCommand::RenameWindow {
                    host_id,
                    session_id,
                    window_id,
                    label,
                });
            }
            RenameTarget::Block { host_id, session_id, block_id } => {
                self.backend.send(HostCommand::RenameBlock {
                    host_id,
                    session_id,
                    block_id,
                    label,
                });
            }
        }
        cx.notify();
    }

    fn open_terminal_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(hid) = self.selected_host_id.clone() else {
            return;
        };
        let Some(bid) = self.focused_block_id.clone() else {
            return;
        };

        // Pre-fill from current single-line terminal selection if any, else reuse last query.
        let selected_seed = self
            .terminals
            .get(&(hid.clone(), bid.clone()))
            .and_then(|tv| tv.read(cx).selected_text_single_line());

        if let Some(ref mut cur) = self.terminal_search {
            if cur.host_id == hid && cur.block_id == bid {
                if let Some(seed) = selected_seed {
                    cur.query = seed.clone();
                    self.last_search_query = seed.clone();
                    cur.input.update(cx, |inp, cx| {
                        inp.text = seed.clone();
                        inp.select_all();
                        cx.notify();
                    });
                    if let Some(st) = self.backend.terminal_state(&hid, &bid) {
                        st.search_set(&seed);
                    }
                } else {
                    cur.input.update(cx, |inp, cx| {
                        inp.select_all();
                        cx.notify();
                    });
                }
                let focus = cur.input.read(cx).focus_handle.clone();
                window.focus(&focus, cx);
                cx.notify();
                return;
            }
            // Clear search highlights on previous pane before switching panes
            if let Some(prev_st) = self.backend.terminal_state(&cur.host_id, &cur.block_id) {
                prev_st.search_set("");
            }
        }

        let initial = selected_seed.unwrap_or_else(|| self.last_search_query.clone());
        let lang = self.lang();
        let placeholder = lang.pick("Find in terminal…", "在终端中搜索…");
        let theme = self.theme;
        let ws_weak = cx.entity().downgrade();
        let hid_change = hid.clone();
        let bid_change = bid.clone();
        let ws_next = ws_weak.clone();
        let ws_prev = ws_weak.clone();
        let ws_cancel = ws_weak.clone();

        let input_entity = cx.new(|cx| {
            let mut inp = TextInputView::new_input(
                "term-search-input",
                initial.clone(),
                placeholder,
                theme,
                true,
                cx,
            );
            inp.height = 24.0;
            inp.font_size = 12.0;
            inp.on_change = Some(Box::new(move |val, _, cx| {
                if let Some(ws) = ws_weak.upgrade() {
                    ws.update(cx, |this, cx| {
                        this.last_search_query = val.clone();
                        if let Some(ref mut s) = this.terminal_search {
                            s.query = val.clone();
                        }
                        if let Some(st) = this.backend.terminal_state(&hid_change, &bid_change) {
                            st.search_set(&val);
                        }
                        cx.notify();
                    });
                }
            }));
            inp.on_submit = Some(Box::new(move |_, _, cx| {
                if let Some(ws) = ws_next.upgrade() {
                    ws.update(cx, |this, cx| {
                        this.step_terminal_search(true, cx);
                    });
                }
            }));
            inp.on_shift_submit = Some(Box::new(move |_, _, cx| {
                if let Some(ws) = ws_prev.upgrade() {
                    ws.update(cx, |this, cx| {
                        this.step_terminal_search(false, cx);
                    });
                }
            }));
            inp.on_cancel = Some(Box::new(move |_, cx| {
                if let Some(ws) = ws_cancel.upgrade() {
                    ws.update(cx, |this, cx| {
                        this.close_terminal_search(cx);
                    });
                }
            }));
            inp
        });

        if !initial.is_empty() {
            if let Some(st) = self.backend.terminal_state(&hid, &bid) {
                st.search_set(&initial);
            }
        }
        let focus = input_entity.read(cx).focus_handle.clone();
        self.terminal_search = Some(TerminalSearchState {
            host_id: hid,
            block_id: bid,
            query: initial,
            input: input_entity,
        });
        window.focus(&focus, cx);
        cx.notify();
    }

    fn close_terminal_search(&mut self, cx: &mut Context<Self>) {
        if let Some(cur) = self.terminal_search.take() {
            if let Some(st) = self.backend.terminal_state(&cur.host_id, &cur.block_id) {
                st.search_set("");
            }
            self.pending_terminal_focus = true;
            cx.notify();
        }
    }

    fn step_terminal_search(&mut self, next: bool, cx: &mut Context<Self>) {
        if let Some(ref cur) = self.terminal_search {
            if !cur.query.is_empty() {
                if let Some(st) = self.backend.terminal_state(&cur.host_id, &cur.block_id) {
                    st.search_step(next);
                    cx.notify();
                }
            }
        }
    }

    fn open_create_worktree_modal(
        &mut self,
        host_id: String,
        session_id: String,
        repo_root: String,
        repo_name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.hovered_pane_wt_menu = None;
        self.context_menu = None;
        let lang = self.lang();
        let theme = self.theme;
        let initial_path = crate::git::suggest_worktree_path(&repo_root, "");
        let ws_weak = cx.entity().downgrade();
        let root_for_suggest = repo_root.clone();

        let ws_path_change = ws_weak.clone();
        let ws_path_submit = ws_weak.clone();
        let ws_path_cancel = ws_weak.clone();
        let ws_path_tab = ws_weak.clone();
        let path_input = cx.new(|cx| {
            let mut inp = TextInputView::new_input(
                "wt-create-path",
                initial_path,
                lang.pick("Target directory path", "目标目录路径"),
                theme,
                false,
                cx,
            );
            inp.on_change = Some(Box::new(move |_, _, cx| {
                if let Some(ws) = ws_path_change.upgrade() {
                    ws.update(cx, |this, _| {
                        if let Some(WorktreeModalState::Create {
                            ref mut path_edited_manually,
                            ref mut error,
                            ..
                        }) = this.worktree_modal
                        {
                            *path_edited_manually = true;
                            *error = None;
                        }
                    });
                }
            }));
            inp.on_submit = Some(Box::new(move |_, _, cx| {
                if let Some(ws) = ws_path_submit.upgrade() {
                    ws.update(cx, |this, cx| this.submit_worktree_modal(cx));
                }
            }));
            inp.on_cancel = Some(Box::new(move |_, cx| {
                if let Some(ws) = ws_path_cancel.upgrade() {
                    ws.update(cx, |this, cx| {
                        this.worktree_modal = None;
                        cx.notify();
                    });
                }
            }));
            inp.on_tab = Some(Box::new(move |_, window, cx| {
                if let Some(ws) = ws_path_tab.upgrade() {
                    ws.update(cx, |this, cx| {
                        if let Some(WorktreeModalState::Create { ref branch_input, .. }) =
                            this.worktree_modal
                        {
                            let fh = branch_input.read(cx).focus_handle.clone();
                            window.focus(&fh, cx);
                        }
                    });
                }
            }));
            inp
        });

        let ws_branch_change = ws_weak.clone();
        let ws_branch_submit = ws_weak.clone();
        let ws_branch_cancel = ws_weak.clone();
        let path_for_tab = path_input.clone();
        let path_for_sync = path_input.clone();
        let branch_input = cx.new(|cx| {
            let mut inp = TextInputView::new_input(
                "wt-create-branch",
                String::new(),
                lang.pick("e.g. feat/my-feature", "例如 feat/my-feature"),
                theme,
                false,
                cx,
            );
            inp.on_change = Some(Box::new(move |val, _, cx| {
                if let Some(ws) = ws_branch_change.upgrade() {
                    let root_c = root_for_suggest.clone();
                    let p_ent = path_for_sync.clone();
                    ws.update(cx, |this, cx| {
                        if let Some(WorktreeModalState::Create {
                            path_edited_manually,
                            ref mut error,
                            ..
                        }) = this.worktree_modal
                        {
                            *error = None;
                            if !path_edited_manually {
                                let suggested = crate::git::suggest_worktree_path(&root_c, &val);
                                p_ent.update(cx, |p, cx| {
                                    p.text = suggested;
                                    p.cursor = p.text.len();
                                    p.anchor = p.cursor;
                                    cx.notify();
                                });
                            }
                        }
                    });
                }
            }));
            inp.on_submit = Some(Box::new(move |_, _, cx| {
                if let Some(ws) = ws_branch_submit.upgrade() {
                    ws.update(cx, |this, cx| this.submit_worktree_modal(cx));
                }
            }));
            inp.on_cancel = Some(Box::new(move |_, cx| {
                if let Some(ws) = ws_branch_cancel.upgrade() {
                    ws.update(cx, |this, cx| {
                        this.worktree_modal = None;
                        cx.notify();
                    });
                }
            }));
            inp.on_tab = Some(Box::new(move |_, window, cx| {
                let fh = path_for_tab.read(cx).focus_handle.clone();
                window.focus(&fh, cx);
            }));
            inp
        });

        let focus = branch_input.read(cx).focus_handle.clone();
        self.worktree_modal = Some(WorktreeModalState::Create {
            host_id,
            session_id,
            repo_root,
            repo_name,
            branch_input,
            path_input,
            path_edited_manually: false,
            open_in_new_tab: true,
            submitting: false,
            request_id: None,
            error: None,
        });
        window.focus(&focus, cx);
        cx.notify();
    }

    #[allow(clippy::too_many_arguments)]
    fn open_delete_worktree_modal(
        &mut self,
        host_id: String,
        session_id: String,
        repo_root: String,
        worktree_path: String,
        dir_name: String,
        branch: String,
        tab_count: usize,
        cx: &mut Context<Self>,
    ) {
        self.hovered_pane_wt_menu = None;
        self.context_menu = None;
        self.worktree_modal = Some(WorktreeModalState::Delete {
            host_id,
            session_id,
            repo_root,
            worktree_path,
            dir_name,
            branch,
            tab_count,
            force: false,
            close_tabs: tab_count > 0,
            submitting: false,
            request_id: None,
            error: None,
        });
        cx.notify();
    }

    fn submit_worktree_modal(&mut self, cx: &mut Context<Self>) {
        let lang = self.lang();
        let req_id = self.next_worktree_req_id;
        self.next_worktree_req_id = self.next_worktree_req_id.wrapping_add(1).max(1);

        match self.worktree_modal.as_mut() {
            Some(WorktreeModalState::Create {
                host_id,
                session_id,
                repo_root,
                branch_input,
                path_input,
                open_in_new_tab,
                submitting,
                request_id,
                error,
                ..
            }) => {
                if *submitting {
                    return;
                }
                let branch = branch_input.read(cx).text.trim().to_string();
                let target_path = path_input.read(cx).text.trim().to_string();
                if branch.is_empty() {
                    *error = Some(lang.pick("Please enter a branch name.", "请输入分支名称。").to_string());
                    cx.notify();
                    return;
                }
                if target_path.is_empty() {
                    *error = Some(lang.pick("Please enter a target path.", "请输入目标目录路径。").to_string());
                    cx.notify();
                    return;
                }
                *submitting = true;
                *request_id = Some(req_id);
                *error = None;
                let hid = host_id.clone();
                let sid = session_id.clone();
                let root = repo_root.clone();
                let open_tab = *open_in_new_tab;
                if open_tab {
                    self.pending_focus_new_window = Some((hid.clone(), sid.clone()));
                }
                self.backend.send(HostCommand::CreateWorktree {
                    request_id: req_id,
                    host_id: hid,
                    session_id: sid,
                    repo_root: root,
                    branch,
                    target_path,
                    open_in_new_tab: open_tab,
                });
                cx.notify();
            }
            Some(WorktreeModalState::Delete {
                host_id,
                session_id,
                repo_root,
                worktree_path,
                force,
                close_tabs,
                submitting,
                request_id,
                error,
                ..
            }) => {
                if *submitting {
                    return;
                }
                *submitting = true;
                *request_id = Some(req_id);
                *error = None;
                self.backend.send(HostCommand::RemoveWorktree {
                    request_id: req_id,
                    host_id: host_id.clone(),
                    session_id: session_id.clone(),
                    repo_root: repo_root.clone(),
                    worktree_path: worktree_path.clone(),
                    force: *force,
                    close_tabs: *close_tabs,
                });
                cx.notify();
            }
            None => {}
        }
    }

    fn select_font_family(&mut self, family: &str, cx: &mut Context<Self>) {
        self.config.font_family = family.to_string();
        let _ = self.config.save();
        self.refresh_from_backend(cx);
    }

    fn step_font_size(&mut self, delta: f32, cx: &mut Context<Self>) {
        self.config.font_size = (self.config.font_size + delta).clamp(10.0, 24.0);
        let _ = self.config.save();
        self.refresh_from_backend(cx);
    }

    fn toggle_copy_on_select(&mut self, cx: &mut Context<Self>) {
        self.config.copy_on_select = !self.config.copy_on_select;
        let mut disk = AppConfig::load();
        disk.copy_on_select = self.config.copy_on_select;
        let _ = disk.save();
        self.refresh_from_backend(cx);
    }

    fn toggle_auto_check_updates(&mut self, cx: &mut Context<Self>) {
        self.config.auto_check_updates = !self.config.auto_check_updates;
        let mut disk = AppConfig::load();
        disk.auto_check_updates = self.config.auto_check_updates;
        let _ = disk.save();
        cx.notify();
    }

    fn toggle_update_ignore_tls_errors(&mut self, cx: &mut Context<Self>) {
        self.config.update_ignore_tls_errors = !self.config.update_ignore_tls_errors;
        let mut disk = AppConfig::load();
        disk.update_ignore_tls_errors = self.config.update_ignore_tls_errors;
        let _ = disk.save();
        cx.notify();
    }

    fn set_update_proxy(&mut self, raw: String, cx: &mut Context<Self>) {
        let trimmed = raw.trim().to_string();
        let next = if trimmed.is_empty() { None } else { Some(trimmed) };
        if self.config.update_proxy != next {
            self.config.update_proxy = next.clone();
            let mut disk = AppConfig::load();
            disk.update_proxy = next;
            let _ = disk.save();
            cx.notify();
        }
    }

    fn clear_update_proxy(&mut self, cx: &mut Context<Self>) {
        self.update_proxy_input
            .update(cx, |inp, cx| inp.set_text(String::new(), cx));
        self.set_update_proxy(String::new(), cx);
    }

    fn check_for_updates(&mut self, silent: bool, cx: &mut Context<Self>) {
        if matches!(
            self.update_status,
            UpdateStatus::Checking | UpdateStatus::Installing(_)
        ) {
            return;
        }
        if !silent {
            self.update_status = UpdateStatus::Checking;
            cx.notify();
        }
        let repo = self.config.update_repo.clone();
        let token = self.config.github_token.clone();
        let ignore_tls = self.config.update_ignore_tls_errors;
        let proxy = self.config.update_proxy.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    check_latest_release(&repo, token.as_deref(), ignore_tls, proxy.as_deref())
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                match result {
                    Ok(UpdateCheckOutcome::Available(upd)) => {
                        view.update_status = UpdateStatus::Available(upd);
                    }
                    Ok(UpdateCheckOutcome::UpToDate { latest, .. }) => {
                        if !silent {
                            view.update_status = UpdateStatus::UpToDate { latest };
                        }
                    }
                    Err(err) => {
                        if !silent {
                            view.update_status = UpdateStatus::Error(err.to_string());
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn install_available_update(&mut self, update: ReleaseUpdate, cx: &mut Context<Self>) {
        if matches!(self.update_status, UpdateStatus::Installing(_)) {
            return;
        }
        self.update_status = UpdateStatus::Installing(UpdateInstallStage::Downloading);
        cx.notify();
        let token = self.config.github_token.clone();
        let ignore_tls = self.config.update_ignore_tls_errors;
        let proxy = self.config.update_proxy.clone();
        let (stage_tx, stage_rx) = async_channel::unbounded::<UpdateInstallStage>();
        cx.spawn(async move |this, cx| {
            while let Ok(stage) = stage_rx.recv().await {
                if this
                    .update(cx, |view, cx| {
                        view.update_status = UpdateStatus::Installing(stage);
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let r = download_and_install(
                        &update,
                        token.as_deref(),
                        ignore_tls,
                        proxy.as_deref(),
                        |stage| {
                            let _ = stage_tx.try_send(stage);
                        },
                    );
                    drop(stage_tx);
                    r
                })
                .await;
            let _ = this.update(cx, |view, cx| match res {
                Ok(()) => {
                    cx.quit();
                }
                Err(err) => {
                    view.update_status = UpdateStatus::Error(err.to_string());
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn open_settings(&mut self, tab: SettingsTab, window: &mut Window, cx: &mut Context<Self>) {
        self.hovered_pane_wt_menu = None;
        self.waiting_open = false;
        self.git_popover_open = false;
        self.action_menu_open = false;
        self.recording_shortcut = None;
        self.shortcut_conflict = None;
        self.settings_open = Some(tab);
        self.add_host_popup = None;
        self.editing_host_id = None;
        self.host_form = None;
        self.add_host_error = None;
        window.focus(&self.modal_focus, cx);
        cx.notify();
    }

    fn make_host_form_input(
        &self,
        id: impl Into<SharedString>,
        initial: String,
        placeholder: impl Into<SharedString>,
        masked: bool,
        cx: &mut Context<Self>,
    ) -> Entity<TextInputView> {
        let theme = self.theme;
        let lang = self.lang();
        let ws_change = cx.entity().downgrade();
        let ws_submit = cx.entity().downgrade();
        let ws_cancel = cx.entity().downgrade();
        let ws_tab = cx.entity().downgrade();
        cx.new(|cx| {
            let mut inp = TextInputView::new_input(id, initial, placeholder, theme, false, cx);
            inp.masked = masked;
            inp.reveal_label = lang.pick("Show", "显示").into();
            inp.hide_label = lang.pick("Hide", "隐藏").into();
            inp.on_change = Some(Box::new(move |_val, _w, cx| {
                if let Some(ws) = ws_change.upgrade() {
                    ws.update(cx, |this, cx| {
                        if this.add_host_error.is_some() {
                            this.add_host_error = None;
                            cx.notify();
                        }
                    });
                }
            }));
            inp.on_submit = Some(Box::new(move |_val, _w, cx| {
                if let Some(ws) = ws_submit.upgrade() {
                    ws.update(cx, |this, cx| {
                        this.submit_add_host(cx);
                    });
                }
            }));
            inp.on_cancel = Some(Box::new(move |_w, cx| {
                if let Some(ws) = ws_cancel.upgrade() {
                    ws.update(cx, |this, cx| {
                        this.cancel_host_form(cx);
                    });
                }
            }));
            inp.on_tab = Some(Box::new(move |shift, window, cx| {
                if let Some(ws) = ws_tab.upgrade() {
                    ws.update(cx, |this, cx| {
                        this.cycle_host_form_focus(shift, window, cx);
                    });
                }
            }));
            inp
        })
    }

    fn make_jump_hop_row(
        &self,
        id: u64,
        host: String,
        password: String,
        cx: &mut Context<Self>,
    ) -> JumpHopRowState {
        let lang = self.lang();
        let host_inp = self.make_host_form_input(
            format!("host-hop-addr-{id}"),
            host,
            lang.pick("user@bastion[:port] or alias", "user@跳板机[:端口] 或 SSH 别名"),
            false,
            cx,
        );
        let pw_inp = self.make_host_form_input(
            format!("host-hop-pw-{id}"),
            password,
            lang.pick("Password (opt.)", "密码（可选）"),
            true,
            cx,
        );
        JumpHopRowState {
            id,
            host: host_inp,
            password: pw_inp,
        }
    }

    fn init_host_form(
        &mut self,
        label: String,
        address: String,
        password: String,
        hops: Vec<JumpHopConfig>,
        backend: HostBackend,
        cx: &mut Context<Self>,
    ) {
        let lang = self.lang();
        let addr_ph = if backend == HostBackend::HerdrCore {
            lang.pick("ssh://user@host, alias, or local://", "ssh://user@host、SSH 别名或 local://")
        } else {
            lang.pick("ssh://user@host, Tailscale, HTTP, or local://", "ssh://user@host、Tailscale、HTTP 或 local://")
        };
        let label_inp = self.make_host_form_input(
            "host-form-label",
            label,
            lang.pick("Name (optional)", "名称（可选）"),
            false,
            cx,
        );
        let addr_inp = self.make_host_form_input("host-form-addr", address, addr_ph, false, cx);
        let pw_inp = self.make_host_form_input(
            "host-form-pw",
            password,
            lang.pick(
                "Target SSH Password (optional, blank = key / agent)",
                "目标主机 SSH 密码（可选，留空使用密钥 / agent）",
            ),
            true,
            cx,
        );
        let mut next_hop_id = 1u64;
        let hop_rows = hops
            .into_iter()
            .map(|h| {
                let rid = next_hop_id;
                next_hop_id += 1;
                self.make_jump_hop_row(rid, h.host, h.password.unwrap_or_default(), cx)
            })
            .collect();
        self.host_form = Some(HostFormState {
            label: label_inp,
            address: addr_inp,
            password: pw_inp,
            hops: hop_rows,
            next_hop_id,
        });
    }

    fn add_jump_hop_row(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(next_id) = self.host_form.as_ref().map(|f| f.next_hop_id) else {
            return;
        };
        let row = self.make_jump_hop_row(next_id, String::new(), String::new(), cx);
        let focus = row.host.read(cx).focus_handle.clone();
        if let Some(ref mut form) = self.host_form {
            form.next_hop_id += 1;
            form.hops.push(row);
        }
        window.focus(&focus, cx);
        cx.notify();
    }

    fn remove_jump_hop_row(&mut self, row_id: u64, cx: &mut Context<Self>) {
        if let Some(ref mut form) = self.host_form {
            form.hops.retain(|r| r.id != row_id);
        }
        self.add_host_error = None;
        cx.notify();
    }

    fn cancel_host_form(&mut self, cx: &mut Context<Self>) {
        if self.editing_host_id.is_some() {
            self.editing_host_id = None;
        } else {
            self.add_host_popup = None;
        }
        self.host_form = None;
        self.add_host_error = None;
        cx.notify();
    }

    fn cycle_host_form_focus(&self, shift: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ref form) = self.host_form else {
            return;
        };
        let mut handles: Vec<FocusHandle> = Vec::with_capacity(3 + form.hops.len() * 2);
        handles.push(form.label.read(cx).focus_handle.clone());
        handles.push(form.address.read(cx).focus_handle.clone());
        handles.push(form.password.read(cx).focus_handle.clone());
        for hop in &form.hops {
            handles.push(hop.host.read(cx).focus_handle.clone());
            handles.push(hop.password.read(cx).focus_handle.clone());
        }
        if handles.is_empty() {
            return;
        }
        let cur = handles.iter().position(|h| h.is_focused(window)).unwrap_or(0);
        let next = if shift {
            (cur + handles.len() - 1) % handles.len()
        } else {
            (cur + 1) % handles.len()
        };
        window.focus(&handles[next], cx);
    }

    fn focused_host_form_input(&self, window: &Window, cx: &gpui::App) -> Option<Entity<TextInputView>> {
        let form = self.host_form.as_ref()?;
        for inp in [&form.label, &form.address, &form.password] {
            if inp.read(cx).focus_handle.is_focused(window) {
                return Some(inp.clone());
            }
        }
        for hop in &form.hops {
            if hop.host.read(cx).focus_handle.is_focused(window) {
                return Some(hop.host.clone());
            }
            if hop.password.read(cx).focus_handle.is_focused(window) {
                return Some(hop.password.clone());
            }
        }
        None
    }

    fn open_add_host_popup(
        &mut self,
        tab: AddHostPopupTab,
        from_host_id: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.settings_open = Some(SettingsTab::Hosts);
        self.editing_host_id = None;
        self.add_host_error = None;
        if tab == AddHostPopupTab::Manual {
            self.init_host_form(
                String::new(),
                String::new(),
                String::new(),
                Vec::new(),
                self.add_host_backend,
                cx,
            );
            if let Some(ref form) = self.host_form {
                let focus = form.address.read(cx).focus_handle.clone();
                window.focus(&focus, cx);
            }
        } else {
            self.host_form = None;
            self.backend.send(HostCommand::DiscoverRemotes { from_host_id });
        }
        self.add_host_popup = Some(tab);
        cx.notify();
    }

    fn start_edit_host(&mut self, cfg: &HostConfig, window: &mut Window, cx: &mut Context<Self>) {
        self.add_host_popup = None;
        self.editing_host_id = Some(cfg.id.clone());
        self.add_host_backend = cfg.backend;
        self.add_host_error = None;
        self.init_host_form(
            cfg.label.clone(),
            cfg.url.clone(),
            cfg.ssh_password.clone().unwrap_or_default(),
            cfg.effective_jump_hops(),
            cfg.backend,
            cx,
        );
        if let Some(ref form) = self.host_form {
            let focus = form.label.read(cx).focus_handle.clone();
            window.focus(&focus, cx);
        }
        cx.notify();
    }

    fn toggle_waiting_popover(&mut self, cx: &mut Context<Self>) {
        self.hovered_pane_wt_menu = None;
        if self.pinned_sidebar_panel == Some(PinnedSidebarPanel::Waiting) {
            self.unpin_sidebar_panel(cx);
            return;
        }
        self.waiting_open = !self.waiting_open;
        if self.waiting_open {
            self.waiting_query.clear();
            self.git_popover_open = false;
            self.action_menu_open = false;
            self.recording_shortcut = None;
            self.shortcut_conflict = None;
            self.settings_open = None;
        }
        cx.notify();
    }

    fn toggle_git_popover(&mut self, cx: &mut Context<Self>) {
        self.hovered_pane_wt_menu = None;
        if self.pinned_sidebar_panel == Some(PinnedSidebarPanel::Git) {
            self.unpin_sidebar_panel(cx);
            return;
        }
        self.git_popover_open = !self.git_popover_open;
        if self.git_popover_open {
            self.git_popover_query.clear();
            self.waiting_open = false;
            self.action_menu_open = false;
            self.recording_shortcut = None;
            self.shortcut_conflict = None;
            self.settings_open = None;
            // Gently refresh active focused pane's git worktrees when opening the popover
            self.refresh_active_pane_worktrees();
        }
        cx.notify();
    }

    fn open_action_menu(&mut self, cx: &mut Context<Self>) {
        self.hovered_pane_wt_menu = None;
        self.action_menu_open = !self.action_menu_open;
        if self.action_menu_open {
            self.waiting_open = false;
            self.git_popover_open = false;
            self.settings_open = None;
            self.action_query.clear();
            self.action_selected_idx = 0;
            self.recording_shortcut = None;
            self.shortcut_conflict = None;
        } else {
            self.recording_shortcut = None;
            self.shortcut_conflict = None;
        }
        cx.notify();
    }

    fn filtered_actions(&self) -> Vec<AppAction> {
        let lang = self.lang();
        AppAction::ALL
            .iter()
            .copied()
            .filter(|&a| action_matches_query(a, &self.config, lang, &self.action_query))
            .collect()
    }

    fn run_action(&mut self, action: AppAction, window: &mut Window, cx: &mut Context<Self>) {
        match action {
            AppAction::ActionMenu => self.open_action_menu(cx),
            AppAction::ShowWaiting => self.toggle_waiting_popover(cx),
            AppAction::ToggleSidebar => self.toggle_sidebar(cx),
            AppAction::NewTab => {
                if let (Some(hid), Some(sid)) = (self.selected_host_id.clone(), self.selected_session_id.clone()) {
                    let shell = self.default_shell_for_host(&hid);
                    self.pending_focus_new_window = Some((hid.clone(), sid.clone()));
                    self.backend.send(HostCommand::NewWindow {
                        host_id: hid,
                        session_id: sid,
                        anchor_block_id: self.focused_block_id.clone(),
                        shell,
                    });
                }
            }
            AppAction::NewFloatingPane => {
                if let (Some(hid), Some(sid)) = (self.selected_host_id.clone(), self.selected_session_id.clone()) {
                    let shell = self.default_shell_for_host(&hid);
                    self.pending_focus_new_block = Some((hid.clone(), sid.clone()));
                    self.backend.send(HostCommand::NewFloatingPane {
                        host_id: hid,
                        session_id: sid,
                        window_id: self.selected_window_id.clone(),
                        anchor_block_id: self.focused_block_id.clone(),
                        shell,
                    });
                }
            }
            AppAction::ToggleFloatPane => {
                if let (Some(hid), Some(sid), Some(bid)) = (
                    self.selected_host_id.clone(),
                    self.selected_session_id.clone(),
                    self.focused_block_id.clone(),
                ) {
                    let active_win = self
                        .snapshots
                        .iter()
                        .find(|h| h.config.id == hid)
                        .and_then(|h| h.views.get(&sid))
                        .and_then(|v| {
                            self.selected_window_id
                                .as_deref()
                                .and_then(|wid| v.windows.iter().find(|w| w.window_id == wid))
                                .or_else(|| v.windows.first())
                        });
                    if let Some(win) = active_win {
                        if win.is_block_floating(&bid) {
                            self.backend.send(HostCommand::UnfloatBlock {
                                host_id: hid,
                                session_id: sid,
                                block_id: bid,
                                anchor_tiled_block_id: win.first_tiled_block_id().map(String::from),
                            });
                        } else if win.terminal_blocks().len() > 1 {
                            self.backend.send(HostCommand::FloatBlock {
                                host_id: hid,
                                session_id: sid,
                                window_id: Some(win.window_id.clone()),
                                block_id: bid,
                            });
                        }
                    }
                }
            }
            AppAction::SplitRight | AppAction::SplitDown => {
                if let (Some(hid), Some(sid), Some(bid)) = (
                    self.selected_host_id.clone(),
                    self.selected_session_id.clone(),
                    self.focused_block_id.clone(),
                ) {
                    let dir = if action == AppAction::SplitDown { "vertical" } else { "horizontal" };
                    let shell = self.default_shell_for_host(&hid);
                    self.pending_focus_new_block = Some((hid.clone(), sid.clone()));
                    self.backend.send(HostCommand::SplitBlock {
                        host_id: hid,
                        session_id: sid,
                        anchor_block_id: bid,
                        direction: dir.into(),
                        shell,
                    });
                }
            }
            AppAction::ZoomPane => {
                if let (Some(hid), Some(sid), Some(bid)) = (
                    self.selected_host_id.clone(),
                    self.selected_session_id.clone(),
                    self.focused_block_id.clone(),
                ) {
                    self.zoom_anim_gen = self.zoom_anim_gen.wrapping_add(1);
                    self.backend.send(HostCommand::ZoomBlock {
                        host_id: hid,
                        session_id: sid,
                        block_id: bid,
                    });
                    cx.notify();
                }
            }
            AppAction::FindInTerminal => {
                self.open_terminal_search(window, cx);
            }
            AppAction::CopyCurrentPath => {
                self.copy_focused_pane_path(cx);
            }
            AppAction::ClearTerminal => {
                if let (Some(hid), Some(sid), Some(bid)) = (
                    self.selected_host_id.clone(),
                    self.selected_session_id.clone(),
                    self.focused_block_id.clone(),
                ) {
                    self.backend.send(HostCommand::ClearBlock {
                        host_id: hid,
                        session_id: sid,
                        block_id: bid,
                    });
                    cx.notify();
                }
            }
            AppAction::ClosePane => {
                if let (Some(hid), Some(sid), Some(bid)) = (
                    self.selected_host_id.clone(),
                    self.selected_session_id.clone(),
                    self.focused_block_id.clone(),
                ) {
                    self.close_block_animated(hid, sid, bid, cx);
                }
            }
            AppAction::CloseTab => {
                if let (Some(hid), Some(sid), Some(wid)) = (
                    self.selected_host_id.clone(),
                    self.selected_session_id.clone(),
                    self.selected_window_id.clone(),
                ) {
                    self.close_window_animated(hid, sid, wid, "Tab".into(), String::new(), cx);
                }
            }
            AppAction::NextPane | AppAction::PrevPane => {
                self.navigate_pane_cycle(action == AppAction::NextPane, cx);
            }
            AppAction::FocusPaneUp => {
                self.navigate_pane_direction(PaneFocusDirection::Up, cx);
            }
            AppAction::FocusPaneDown => {
                self.navigate_pane_direction(PaneFocusDirection::Down, cx);
            }
            AppAction::FocusPaneLeft => {
                self.navigate_pane_direction(PaneFocusDirection::Left, cx);
            }
            AppAction::FocusPaneRight => {
                self.navigate_pane_direction(PaneFocusDirection::Right, cx);
            }
            AppAction::NextTab | AppAction::PrevTab => {
                if let (Some(hid), Some(sid)) = (self.selected_host_id.as_deref(), self.selected_session_id.as_deref()) {
                    if let Some(h) = self.snapshots.iter().find(|h| h.config.id == hid) {
                        if let Some(v) = h.views.get(sid) {
                            if v.windows.len() > 1 {
                                let cur = self
                                    .selected_window_id
                                    .as_deref()
                                    .and_then(|wid| v.windows.iter().position(|w| w.window_id == wid))
                                    .unwrap_or(0);
                                let next = if action == AppAction::NextTab {
                                    (cur + 1) % v.windows.len()
                                } else {
                                    (cur + v.windows.len() - 1) % v.windows.len()
                                };
                                let wid = v.windows[next].window_id.clone();
                                self.select_window(wid, cx);
                            }
                        }
                    }
                }
            }
            AppAction::SelectTab1
            | AppAction::SelectTab2
            | AppAction::SelectTab3
            | AppAction::SelectTab4
            | AppAction::SelectTab5
            | AppAction::SelectTab6
            | AppAction::SelectTab7
            | AppAction::SelectTab8
            | AppAction::SelectTab9 => {
                if let Some(target_slot) = action.select_tab_index() {
                    if let (Some(hid), Some(sid)) = (self.selected_host_id.as_deref(), self.selected_session_id.as_deref()) {
                        if let Some(h) = self.snapshots.iter().find(|h| h.config.id == hid) {
                            if let Some(v) = h.views.get(sid) {
                                if !v.windows.is_empty() {
                                    let idx = if target_slot == 8 {
                                        // Cmd+9 / Ctrl+9 / Alt+9 jumps to the last tab
                                        v.windows.len() - 1
                                    } else {
                                        target_slot
                                    };
                                    if let Some(win) = v.windows.get(idx) {
                                        let wid = win.window_id.clone();
                                        self.select_window(wid, cx);
                                    }
                                }
                            }
                        }
                    }
                }
            }
            AppAction::NewSession => {
                let target_host = self.selected_host_id.clone().or_else(|| {
                    self.snapshots
                        .iter()
                        .find(|h| h.status == ConnStatus::Online)
                        .map(|h| h.config.id.clone())
                });
                if let Some(hid) = target_host {
                    let shell = self.default_shell_for_host(&hid);
                    self.pending_focus_new_session = Some(hid.clone());
                    self.backend.send(HostCommand::NewSession {
                        host_id: hid,
                        label: None,
                        shell,
                    });
                }
            }
            AppAction::RenameSession => {
                if let (Some(hid), Some(sid)) = (self.selected_host_id.clone(), self.selected_session_id.clone()) {
                    let current = self
                        .snapshots
                        .iter()
                        .find(|h| h.config.id == hid)
                        .and_then(|h| h.sessions.iter().find(|s| s.session_id == sid))
                        .map(|s| s.label.clone())
                        .unwrap_or_default();
                    self.open_rename_dialog(
                        RenameTarget::Session { host_id: hid, session_id: sid },
                        current,
                        window,
                        cx,
                    );
                }
            }
            AppAction::RenameTab => {
                if let (Some(hid), Some(sid), Some(wid)) = (
                    self.selected_host_id.clone(),
                    self.selected_session_id.clone(),
                    self.selected_window_id.clone(),
                ) {
                    let current = self
                        .snapshots
                        .iter()
                        .find(|h| h.config.id == hid)
                        .and_then(|h| h.views.get(&sid))
                        .and_then(|v| v.windows.iter().find(|w| w.window_id == wid))
                        .and_then(|w| custom_window_label(w).map(String::from))
                        .unwrap_or_default();
                    self.open_rename_dialog(
                        RenameTarget::Window {
                            host_id: hid,
                            session_id: sid,
                            window_id: wid,
                        },
                        current,
                        window,
                        cx,
                    );
                }
            }
            AppAction::RenamePane => {
                if let (Some(hid), Some(sid), Some(bid)) = (
                    self.selected_host_id.clone(),
                    self.selected_session_id.clone(),
                    self.focused_block_id.clone(),
                ) {
                    let current = self
                        .snapshots
                        .iter()
                        .find(|h| h.config.id == hid)
                        .and_then(|h| h.views.get(&sid))
                        .and_then(|v| {
                            v.windows
                                .iter()
                                .flat_map(|w| w.blocks())
                                .find(|b| b.block_id == bid)
                                .and_then(|b| custom_block_label(b.label.as_deref()).map(String::from))
                        })
                        .unwrap_or_default();
                    self.open_rename_dialog(
                        RenameTarget::Block {
                            host_id: hid,
                            session_id: sid,
                            block_id: bid,
                        },
                        current,
                        window,
                        cx,
                    );
                }
            }
            AppAction::SyncHosts => {
                if let Some(hid) = self
                    .snapshots
                    .iter()
                    .find(|h| h.status == ConnStatus::Online)
                    .map(|h| h.config.id.clone())
                {
                    self.backend.send(HostCommand::ImportHosts { from_host_id: hid });
                }
            }
            AppAction::ManageHosts => self.open_settings(SettingsTab::Hosts, window, cx),
            AppAction::FontIncrease => self.step_font_size(1.0, cx),
            AppAction::FontDecrease => self.step_font_size(-1.0, cx),
            AppAction::FontReset => {
                self.config.font_size = 13.0;
                let _ = self.config.save();
                self.refresh_from_backend(cx);
            }
            AppAction::CheckForUpdates => {
                self.open_settings(SettingsTab::General, window, cx);
                self.check_for_updates(false, cx);
            }
            AppAction::OpenSettings => self.open_settings(SettingsTab::General, window, cx),
        }
    }

    fn get_or_create_terminal(
        &mut self,
        host_id: &str,
        session_id: &str,
        block_id: &str,
        cx: &mut Context<Self>,
    ) -> Entity<TerminalView> {
        let key = (host_id.to_string(), block_id.to_string());
        if let Some(existing) = self.terminals.get(&key) {
            return existing.clone();
        }
        let backend = self.backend.clone();
        let font_size = self.config.font_size;
        let font_family = self.config.font_family.clone();
        let theme = self.theme;
        let lang = self.lang();
        let copy_on_select = self.config.copy_on_select;
        let win_preset = self.config.windows_shortcut_preset;
        let focused = self.focused_block_id.as_deref() == Some(block_id);
        let hid = host_id.to_string();
        let sid = session_id.to_string();
        let bid = block_id.to_string();
        let entity = cx.new(|cx| {
            TerminalView::new(
                hid,
                sid,
                bid,
                backend,
                font_size,
                font_family,
                theme,
                lang,
                copy_on_select,
                win_preset,
                focused,
                cx,
            )
        });
        self.terminals.insert(key, entity.clone());
        entity
    }

    fn handle_global_key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let ks = &ev.keystroke;
        if (self.floating_drag.is_some() || self.split_drag.is_some())
            && ks.key.eq_ignore_ascii_case("escape")
        {
            self.floating_drag = None;
            self.split_drag = None;
            cx.notify();
            cx.stop_propagation();
            return;
        }
        if self.rename_dialog.is_some() {
            if ks.key.eq_ignore_ascii_case("escape") {
                self.rename_dialog = None;
                cx.notify();
                cx.stop_propagation();
            }
            return;
        }
        if self.worktree_modal.is_some() {
            if ks.key.eq_ignore_ascii_case("escape") {
                self.worktree_modal = None;
                cx.notify();
                cx.stop_propagation();
            } else if matches!(self.worktree_modal, Some(WorktreeModalState::Delete { .. }))
                && (ks.key.eq_ignore_ascii_case("enter") || ks.key.eq_ignore_ascii_case("return"))
            {
                self.submit_worktree_modal(cx);
                cx.stop_propagation();
            }
            return;
        }
        if self.about_open {
            if ks.key.eq_ignore_ascii_case("escape") {
                self.about_open = false;
                cx.notify();
                cx.stop_propagation();
            }
            return;
        }
        if self.context_menu.is_some() {
            if ks.key.eq_ignore_ascii_case("escape") {
                self.context_menu = None;
                cx.notify();
                cx.stop_propagation();
            }
            return;
        }
        if self.hovered_pane_wt_menu.is_some() && ks.key.eq_ignore_ascii_case("escape") {
            self.hovered_pane_wt_menu = None;
            cx.notify();
            cx.stop_propagation();
            return;
        }
        if self.shell_picker_open && ks.key.eq_ignore_ascii_case("escape") {
            self.shell_picker_open = false;
            cx.notify();
            cx.stop_propagation();
            return;
        }
        if self.action_menu_open {
            self.handle_action_menu_key(ev, window, cx);
            return;
        }
        if self.waiting_open {
            self.handle_waiting_key(ev, cx);
            return;
        }
        if self.git_popover_open {
            self.handle_git_popover_key(ev, cx);
            return;
        }
        if self.settings_open.is_some() {
            self.handle_settings_key(ev, cx);
            return;
        }
        if self.is_sidebar_filter_focused(window, cx) {
            return;
        }
        if let Some(ref search) = self.terminal_search {
            let search_focused = search.input.read(cx).focus_handle.is_focused(window);
            if self.config.match_action(ks) == Some(AppAction::FindInTerminal) {
                self.open_terminal_search(window, cx);
                cx.stop_propagation();
                return;
            }
            if ks.key.eq_ignore_ascii_case("escape") {
                self.close_terminal_search(cx);
                cx.stop_propagation();
                return;
            }
            let next_prev_mod = if cfg!(target_os = "macos") {
                ks.modifiers.platform && !ks.modifiers.control && !ks.modifiers.alt
            } else {
                ks.modifiers.control && !ks.modifiers.alt
            };
            if ks.key.eq_ignore_ascii_case("f3")
                || (next_prev_mod && ks.key.eq_ignore_ascii_case("g"))
            {
                self.step_terminal_search(!ks.modifiers.shift, cx);
                cx.stop_propagation();
                return;
            }
            if search_focused {
                return;
            }
        }
        if let Some(action) = self.config.match_action(ks) {
            self.run_action(action, window, cx);
            cx.stop_propagation();
        }
    }

    fn handle_waiting_key(&mut self, ev: &KeyDownEvent, cx: &mut Context<Self>) {
        let ks = &ev.keystroke;
        cx.stop_propagation();
        if self.config.match_action(ks) == Some(AppAction::ShowWaiting) {
            self.waiting_open = false;
            cx.notify();
            return;
        }
        let is_paste = (ks.modifiers.platform || (ks.modifiers.control && !cfg!(target_os = "macos")))
            && ks.key.eq_ignore_ascii_case("v");
        if is_paste {
            if let Some(item) = cx.read_from_clipboard() {
                if let Some(text) = item.text() {
                    let clean: String = text.chars().filter(|c| !c.is_control()).collect();
                    if !clean.is_empty() {
                        self.waiting_query.push_str(&clean);
                        cx.notify();
                    }
                }
            }
            return;
        }
        match ks.key.to_ascii_lowercase().as_str() {
            "escape" => {
                if !self.waiting_query.is_empty() {
                    self.waiting_query.clear();
                } else {
                    self.waiting_open = false;
                }
                cx.notify();
            }
            "backspace" => {
                if ks.modifiers.platform || ks.modifiers.control {
                    self.waiting_query.clear();
                } else {
                    self.waiting_query.pop();
                }
                cx.notify();
            }
            _ => {
                if let Some(ch) = ks.key_char.as_deref() {
                    if !ks.modifiers.platform
                        && !ks.modifiers.control
                        && !ks.modifiers.alt
                        && !ch.chars().any(|c| c.is_control())
                    {
                        self.waiting_query.push_str(ch);
                        cx.notify();
                    }
                }
            }
        }
    }

    fn handle_git_popover_key(&mut self, ev: &KeyDownEvent, cx: &mut Context<Self>) {
        let ks = &ev.keystroke;
        cx.stop_propagation();
        let is_paste = (ks.modifiers.platform || (ks.modifiers.control && !cfg!(target_os = "macos")))
            && ks.key.eq_ignore_ascii_case("v");
        if is_paste {
            if let Some(item) = cx.read_from_clipboard() {
                if let Some(text) = item.text() {
                    let clean: String = text.chars().filter(|c| !c.is_control()).collect();
                    if !clean.is_empty() {
                        self.git_popover_query.push_str(&clean);
                        cx.notify();
                    }
                }
            }
            return;
        }
        match ks.key.to_ascii_lowercase().as_str() {
            "escape" => {
                if !self.git_popover_query.is_empty() {
                    self.git_popover_query.clear();
                } else {
                    self.git_popover_open = false;
                }
                cx.notify();
            }
            "backspace" => {
                if ks.modifiers.platform || ks.modifiers.control {
                    self.git_popover_query.clear();
                } else {
                    self.git_popover_query.pop();
                }
                cx.notify();
            }
            _ => {
                if let Some(ch) = ks.key_char.as_deref() {
                    if !ks.modifiers.platform
                        && !ks.modifiers.control
                        && !ks.modifiers.alt
                        && !ch.chars().any(|c| c.is_control())
                    {
                        self.git_popover_query.push_str(ch);
                        cx.notify();
                    }
                }
            }
        }
    }

    fn handle_action_menu_key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let ks = &ev.keystroke;
        // Conflict confirmation prompt active: Enter confirms deleting conflicts, Esc cancels!
        if let Some(pending) = self.shortcut_conflict.clone() {
            cx.stop_propagation();
            if ks.key.eq_ignore_ascii_case("escape") {
                self.shortcut_conflict = None;
                cx.notify();
                return;
            }
            if ks.key.eq_ignore_ascii_case("enter") || ks.key.eq_ignore_ascii_case("return") {
                self.config.assign_shortcut(
                    pending.target_action,
                    pending.replace_idx,
                    pending.shortcut,
                    true,
                );
                let _ = self.config.save();
                self.shortcut_conflict = None;
                cx.notify();
                return;
            }
            return;
        }

        // Inline shortcut recording mode! `(action, Some(idx))` replaces idx, `(action, None)` adds a new shortcut.
        if let Some((target_action, replace_idx)) = self.recording_shortcut {
            cx.stop_propagation();
            if ks.key.eq_ignore_ascii_case("escape") {
                self.recording_shortcut = None;
                cx.notify();
                return;
            }
            if ks.key.eq_ignore_ascii_case("backspace") && !ks.modifiers.platform && !ks.modifiers.control && !ks.modifiers.alt {
                if let Some(idx) = replace_idx {
                    self.config.remove_shortcut_at(target_action, idx);
                } else {
                    self.config.clear_shortcuts(target_action);
                }
                let _ = self.config.save();
                self.recording_shortcut = None;
                cx.notify();
                return;
            }
            if let Some(shortcut) = Shortcut::from_keystroke(ks) {
                let conflicts = self.config.find_conflicts(target_action, &shortcut);
                self.recording_shortcut = None;
                if conflicts.is_empty() {
                    self.config
                        .assign_shortcut(target_action, replace_idx, shortcut, false);
                    let _ = self.config.save();
                } else {
                    self.shortcut_conflict = Some(PendingShortcutConflict {
                        target_action,
                        replace_idx,
                        shortcut,
                        conflicts,
                    });
                }
                cx.notify();
            }
            return;
        }

        cx.stop_propagation();
        if self.config.match_action(ks) == Some(AppAction::ActionMenu) {
            self.action_menu_open = false;
            cx.notify();
            return;
        }
        let is_paste = (ks.modifiers.platform || (ks.modifiers.control && !cfg!(target_os = "macos")))
            && ks.key.eq_ignore_ascii_case("v");
        if is_paste {
            if let Some(item) = cx.read_from_clipboard() {
                if let Some(text) = item.text() {
                    let clean: String = text.chars().filter(|c| !c.is_control()).collect();
                    if !clean.is_empty() {
                        self.action_query.push_str(&clean);
                        self.action_selected_idx = 0;
                        cx.notify();
                    }
                }
            }
            return;
        }
        match ks.key.to_ascii_lowercase().as_str() {
            "escape" => {
                if !self.action_query.is_empty() {
                    self.action_query.clear();
                    self.action_selected_idx = 0;
                } else {
                    self.action_menu_open = false;
                }
                cx.notify();
            }
            "down" => {
                let len = self.filtered_actions().len();
                if len > 0 {
                    self.action_selected_idx = (self.action_selected_idx + 1) % len;
                    cx.notify();
                }
            }
            "up" => {
                let len = self.filtered_actions().len();
                if len > 0 {
                    self.action_selected_idx = (self.action_selected_idx + len - 1) % len;
                    cx.notify();
                }
            }
            "enter" | "return" => {
                let items = self.filtered_actions();
                if let Some(&act) = items.get(self.action_selected_idx) {
                    self.action_menu_open = false;
                    self.run_action(act, window, cx);
                    cx.notify();
                }
            }
            "backspace" => {
                if ks.modifiers.platform || ks.modifiers.control {
                    self.action_query.clear();
                } else {
                    self.action_query.pop();
                }
                self.action_selected_idx = 0;
                cx.notify();
            }
            _ => {
                if let Some(ch) = ks.key_char.as_deref() {
                    if !ks.modifiers.platform && !ks.modifiers.control && !ks.modifiers.alt && !ch.chars().any(|c| c.is_control()) {
                        self.action_query.push_str(ch);
                        self.action_selected_idx = 0;
                        cx.notify();
                    }
                }
            }
        }
    }

    fn handle_settings_key(&mut self, ev: &KeyDownEvent, cx: &mut Context<Self>) {
        let ks = &ev.keystroke;
        // Shortcut conflict confirmation inside Settings -> Shortcuts
        if let Some(pending) = self.shortcut_conflict.clone() {
            cx.stop_propagation();
            if ks.key.eq_ignore_ascii_case("escape") {
                self.shortcut_conflict = None;
                cx.notify();
                return;
            }
            if ks.key.eq_ignore_ascii_case("enter") || ks.key.eq_ignore_ascii_case("return") {
                self.config.assign_shortcut(
                    pending.target_action,
                    pending.replace_idx,
                    pending.shortcut,
                    true,
                );
                let _ = self.config.save();
                self.shortcut_conflict = None;
                cx.notify();
                return;
            }
            return;
        }
        // Shortcut recording inside Settings -> Shortcuts
        if let Some((target_action, replace_idx)) = self.recording_shortcut {
            cx.stop_propagation();
            if ks.key.eq_ignore_ascii_case("escape") {
                self.recording_shortcut = None;
                cx.notify();
                return;
            }
            if ks.key.eq_ignore_ascii_case("backspace")
                && !ks.modifiers.platform
                && !ks.modifiers.control
                && !ks.modifiers.alt
            {
                if let Some(idx) = replace_idx {
                    self.config.remove_shortcut_at(target_action, idx);
                } else {
                    self.config.clear_shortcuts(target_action);
                }
                let _ = self.config.save();
                self.recording_shortcut = None;
                cx.notify();
                return;
            }
            if let Some(shortcut) = Shortcut::from_keystroke(ks) {
                let conflicts = self.config.find_conflicts(target_action, &shortcut);
                self.recording_shortcut = None;
                if conflicts.is_empty() {
                    self.config
                        .assign_shortcut(target_action, replace_idx, shortcut, false);
                    let _ = self.config.save();
                } else {
                    self.shortcut_conflict = Some(PendingShortcutConflict {
                        target_action,
                        replace_idx,
                        shortcut,
                        conflicts,
                    });
                }
                cx.notify();
            }
            return;
        }
        if ks.key.eq_ignore_ascii_case("escape") {
            if self.language_dropdown_open {
                self.language_dropdown_open = false;
            } else if self.editing_host_id.is_some() {
                self.editing_host_id = None;
                self.host_form = None;
                self.add_host_error = None;
            } else if self.add_host_popup.is_some() {
                self.add_host_popup = None;
                self.host_form = None;
                self.add_host_error = None;
            } else {
                self.settings_open = None;
                self.host_form = None;
                self.add_host_error = None;
            }
            cx.notify();
            cx.stop_propagation();
        }
    }

    fn submit_add_host(&mut self, cx: &mut Context<Self>) {
        let Some(ref form) = self.host_form else {
            return;
        };
        let backend = self.add_host_backend;
        let raw_label = form.label.read(cx).text.clone();
        let raw_addr = form.address.read(cx).text.clone();
        let raw_pw = form.password.read(cx).text.clone();
        let raw_hops: Vec<(String, String)> = form
            .hops
            .iter()
            .map(|row| (row.host.read(cx).text.clone(), row.password.read(cx).text.clone()))
            .collect();

        let (base_addr, inline_jump) = split_inline_jump(&raw_addr);
        let mut hop_inputs = raw_hops;
        if hop_inputs.iter().all(|(h, _)| h.trim().is_empty()) {
            if let Some(j) = inline_jump {
                if !j.trim().is_empty() {
                    hop_inputs.push((j, String::new()));
                }
            }
        }
        let jump_hops = match normalize_jump_hops(&hop_inputs) {
            Ok(h) => h,
            Err(err) => {
                self.add_host_error = Some(err);
                cx.notify();
                return;
            }
        };
        let jump_host = if jump_hops.is_empty() {
            None
        } else {
            Some(
                jump_hops
                    .iter()
                    .map(|h| h.host.as_str())
                    .collect::<Vec<_>>()
                    .join(","),
            )
        };

        match normalize_host_url_for_backend(&base_addr, backend) {
            Ok(url) => {
                let is_ssh = url.starts_with("ssh://");
                let ssh_password = if !raw_pw.is_empty() && is_ssh {
                    Some(raw_pw)
                } else {
                    None
                };
                let final_hops = if is_ssh { jump_hops } else { Vec::new() };
                let final_jump_host = if is_ssh { jump_host } else { None };
                if let Some(edit_id) = self.editing_host_id.take() {
                    let existing_icon = self
                        .snapshots
                        .iter()
                        .find(|h| h.config.id == edit_id)
                        .and_then(|h| h.config.icon.clone());
                    let mut cfg =
                        HostConfig::new_full(raw_label, url, backend, final_jump_host);
                    cfg.id = edit_id;
                    cfg.icon = existing_icon;
                    cfg.jump_hops = final_hops;
                    cfg.ssh_password = ssh_password;
                    self.backend.send(HostCommand::UpdateHost { config: cfg });
                } else {
                    let mut cfg =
                        HostConfig::new_full(raw_label, url, backend, final_jump_host);
                    cfg.jump_hops = final_hops;
                    cfg.ssh_password = ssh_password;
                    self.backend.send(HostCommand::AddHost { config: cfg });
                    self.add_host_popup = None;
                }
                self.host_form = None;
                self.add_host_error = None;
                cx.notify();
            }
            Err(err) => {
                self.add_host_error = Some(err);
                cx.notify();
            }
        }
    }

    fn add_discovered_remote(
        &mut self,
        remote: &DiscoveredRemote,
        override_backend: Option<HostBackend>,
        cx: &mut Context<Self>,
    ) {
        let backend = override_backend.unwrap_or(remote.backend);
        let cfg = HostConfig::new_full(
            remote.label.clone(),
            remote.url.clone(),
            backend,
            remote.jump_host.clone(),
        );
        self.backend.send(HostCommand::AddHost { config: cfg });
        cx.notify();
    }

    // ---- Level 1: Rex macOS-style Left Sidebar (Hosts & Sessions) ----

    fn render_sidebar(
        &mut self,
        is_fullscreen: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let t = self.theme;
        let selected_hid = self.selected_host_id.clone();
        let selected_sid = self.selected_session_id.clone();
        let waiting_open = self.waiting_open;
        let git_popover_open = self.git_popover_open;
        let pinned_panel = self.pinned_sidebar_panel;
        let eye_pinned = pinned_panel == Some(PinnedSidebarPanel::Waiting);
        let git_pinned = pinned_panel == Some(PinnedSidebarPanel::Git);
        let has_git_repos = self.snapshots.iter().any(|h| !h.git_repos.is_empty());
        let action_menu_open = self.action_menu_open;
        let snapshots = self.snapshots.clone();
        let target_open = self.sidebar_open;
        let anim_id = SharedString::from(format!("sidebar-slide-{}", self.sidebar_anim_gen));
        let filter_query = self.sidebar_filter_query.clone();
        let has_filter_query = !filter_query.trim().is_empty();
        let filter_focused = self.is_sidebar_filter_focused(window, cx);
        let window_active = window.is_window_active();
        let show_filter_bar = self.sidebar_filter_hovered || filter_focused || has_filter_query;
        if show_filter_bar != self.sidebar_filter_was_shown {
            self.sidebar_filter_was_shown = show_filter_bar;
            self.sidebar_filter_anim_gen = self.sidebar_filter_anim_gen.wrapping_add(1);
        }
        let filter_anim_gen = self.sidebar_filter_anim_gen;

        let mut attentions: Vec<(String, String, String, String, String, BlockMeta)> = Vec::new();
        let mut any_active_agent = false;
        for h in &snapshots {
            if h.status != ConnStatus::Online {
                continue;
            }
            for s in &h.sessions {
                if let Some(v) = h.views.get(&s.session_id) {
                    for w in &v.windows {
                        for b in w.terminal_blocks() {
                            if let Some(m) = h.blocks.get(&b.block_id) {
                                if let Some(st) = m.top_status() {
                                    any_active_agent = true;
                                    if st.state == "blocked" || st.state == "error" {
                                        attentions.push((
                                            h.config.id.clone(),
                                            s.session_id.clone(),
                                            w.window_id.clone(),
                                            b.block_id.clone(),
                                            h.config.label.clone(),
                                            m.clone(),
                                        ));
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        let has_waiting = !attentions.is_empty();

        let lang = self.lang();
        let sc_sidebar = self.shortcut_hint(AppAction::ToggleSidebar);
        let sc_waiting = self.shortcut_hint(AppAction::ShowWaiting);
        let sc_action = self.shortcut_hint(AppAction::ActionMenu);
        let sc_settings = self.shortcut_hint(AppAction::OpenSettings);
        let sc_hosts = self.shortcut_hint(AppAction::ManageHosts);

        let pinned_border = rgba((t.accent << 8) | if t.dark { 0x88 } else { 0x70 });

        // Filter NEEDS YOU attention items when a sidebar filter query is active (Sessions mode)
        let filtered_attentions: Vec<(String, String, String, String, String, BlockMeta)> =
            if has_filter_query && pinned_panel.is_none() {
                let tokens: Vec<String> = filter_query
                    .split_whitespace()
                    .map(|tok| tok.to_ascii_lowercase())
                    .filter(|tok| !tok.is_empty())
                    .collect();
                attentions
                    .into_iter()
                    .filter(|(_, _, _, _, host_lbl, meta)| {
                        let hay = format!(
                            "{} {} {} {}",
                            host_lbl,
                            block_title(Some(meta)),
                            program_name(Some(meta)),
                            meta.pwd.as_deref().unwrap_or("")
                        )
                        .to_ascii_lowercase();
                        tokens.iter().all(|tok| hay.contains(tok.as_str()))
                    })
                    .collect()
            } else {
                attentions
            };

        let mut visible_hosts: Vec<(HostSnapshot, Vec<SessionSummary>)> = Vec::with_capacity(snapshots.len());
        if pinned_panel.is_none() {
            for host in snapshots {
                if has_filter_query {
                    let matched: Vec<SessionSummary> = host
                        .sessions
                        .iter()
                        .filter(|s| session_matches_filter(&host, s, &filter_query))
                        .cloned()
                        .collect();
                    let host_label_matches = filter_query
                        .split_whitespace()
                        .all(|tok| host.config.label.to_ascii_lowercase().contains(&tok.to_ascii_lowercase()));
                    if !matched.is_empty() || (host.sessions.is_empty() && host_label_matches) {
                        visible_hosts.push((host, matched));
                    }
                } else {
                    let all = host.sessions.clone();
                    visible_hosts.push((host, all));
                }
            }
        }
        let no_session_matches =
            has_filter_query && filtered_attentions.is_empty() && visible_hosts.is_empty();

        let main_sidebar_body: AnyElement = match pinned_panel {
            Some(PinnedSidebarPanel::Waiting) => {
                self.render_pinned_waiting_sidebar(&filter_query, cx).into_any_element()
            }
            Some(PinnedSidebarPanel::Git) => {
                self.render_pinned_git_sidebar(&filter_query, cx).into_any_element()
            }
            None => div()
                .id("sidebar-scroll")
                .flex_1()
                .overflow_y_scroll()
                .pl(px(10.0))
                .pr(px(0.0))
                .py(px(4.0))
                .flex()
                .flex_col()
                .gap(px(2.0))
                .when(no_session_matches, |el| {
                    el.child(
                        div()
                            .py(px(28.0))
                            .px(px(12.0))
                            .flex()
                            .flex_col()
                            .items_center()
                            .gap(px(4.0))
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(t.text_dim))
                                    .child(lang.pick("No matching sessions", "没有匹配的会话")),
                            )
                            .child(
                                div()
                                    .text_size(px(10.5))
                                    .text_color(rgb(t.text_faint))
                                    .child(lang.pick("Press Esc to clear filter", "按 Esc 清空过滤")),
                            ),
                    )
                })
                .when(!filtered_attentions.is_empty(), |el| {
                    el.child(
                        div()
                            .px(px(8.0))
                            .pt(px(2.0))
                            .pb(px(4.0))
                            .text_size(px(10.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(t.blocked))
                            .child(format!(
                                "{} · {}",
                                lang.pick("NEEDS YOU", "等待处理"),
                                filtered_attentions.len()
                            )),
                    )
                    .children(filtered_attentions.into_iter().map(|(hid, sid, wid, bid, host_lbl, meta)| {
                        let is_err = meta.top_status().map(|s| s.state.as_str()) == Some("error");
                        let accent = if is_err { t.error } else { t.blocked };
                        let prog = program_name(Some(&meta));
                        let title = block_title(Some(&meta));
                        div()
                            .id(SharedString::from(format!("attn-{hid}-{bid}")))
                            .px(px(10.0))
                            .py(px(7.0))
                            .mb(px(4.0))
                            .rounded(px(11.0))
                            .bg(rgba((accent << 8) | 0x1E))
                            .border_1()
                            .border_color(rgba((accent << 8) | 0x48))
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.focus_pane(hid.clone(), sid.clone(), wid.clone(), bid.clone(), cx);
                            }))
                            .child(program_badge(&prog, &t))
                            .child(
                                div()
                                    .flex_1()
                                    .overflow_hidden()
                                    .flex()
                                    .flex_col()
                                    .child(
                                        div()
                                            .text_size(px(12.0))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(rgb(t.text))
                                            .truncate()
                                            .child(title),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(10.5))
                                            .text_color(rgb(t.text_dim))
                                            .truncate()
                                            .child(host_lbl),
                                    ),
                            )
                    }))
                })
                .children(visible_hosts.into_iter().enumerate().map(|(idx, (host, filtered_sessions))| {
                    let hid = host.config.id.clone();
                    let is_local = host.config.url.starts_with("local://");
                    let icon_color = match host.status {
                        ConnStatus::Offline => t.blocked,
                        ConnStatus::Connecting => t.text_faint,
                        ConnStatus::Online => t.text_dim,
                    };
                    let host_icon_el: AnyElement = match host.status {
                        ConnStatus::Offline => icon_alert(icon_color, 13.0).into_any_element(),
                        _ if is_local => icon_laptop(icon_color, 13.0).into_any_element(),
                        _ => icon_globe(icon_color, 13.0).into_any_element(),
                    };
                    let host_lbl_tip = host.config.label.clone();
                    let session_ids: Vec<String> = host.sessions.iter().map(|s| s.session_id.clone()).collect();
                    // Auto-expand collapsed hosts while filtering so matches are immediately visible
                    let is_collapsed = !has_filter_query && self.collapsed_hosts.contains(&hid);
                    let is_collapsing = !has_filter_query && self.collapsing_hosts.contains(&hid);
                    let expand_gen = self.host_expand_gen.get(&hid).copied().unwrap_or(0);
                    let collapsed_session_count = filtered_sessions.len();
                    let sessions_to_show: Vec<SessionSummary> = if is_collapsed && !is_collapsing {
                        Vec::new()
                    } else {
                        filtered_sessions
                    };
                    let host_group = SharedString::from(format!("host-hdr-{hid}"));
                    let hid_toggle = hid.clone();
                    let hid_end_chk = hid.clone();
                    let hid_end_drop = hid.clone();
                    let est_list_h = ((sessions_to_show.len().max(1) as f32) * 38.0 + 12.0).max(44.0);
                    let session_rows_el = div()
                        .flex()
                        .flex_col()
                        .when(!is_collapsed && host.sessions.is_empty() && host.status != ConnStatus::Online, |el| {
                            let msg = host
                                .error
                                .clone()
                                .unwrap_or_else(|| lang.pick("Connecting…", "正在连接…").to_string());
                            el.child(
                                div()
                                    .px(px(10.0))
                                    .py(px(3.0))
                                    .text_size(px(11.0))
                                    .text_color(rgb(if host.status == ConnStatus::Offline { t.blocked } else { t.text_faint }))
                                    .truncate()
                                    .child(msg),
                            )
                        })
                        // Modern Rex-style pill rows for Sessions
                        .children(sessions_to_show.into_iter().map(|session| {
                            let sid = session.session_id.clone();
                            let is_sel = selected_hid.as_deref() == Some(hid.as_str())
                                && selected_sid.as_deref() == Some(sid.as_str());
                            let view = host.views.get(&sid);
                            let win_count = view.map(|v| v.windows.len()).unwrap_or(0);
                            let metas: Vec<&BlockMeta> = view
                                .map(|v| {
                                    v.windows
                                        .iter()
                                        .flat_map(|w| w.terminal_blocks())
                                        .filter_map(|b| host.blocks.get(&b.block_id))
                                        .collect()
                                })
                                .unwrap_or_default();
                            let top_state = metas
                                .iter()
                                .filter_map(|m| m.top_status())
                                .max_by_key(|s| status_rank(&s.state))
                                .map(|s| s.state.clone());
                            let active_wid_for_session = if is_sel {
                                self.selected_window_id.as_deref()
                            } else {
                                view.and_then(|v| v.active_window_id.as_deref())
                            };
                            let mut session_icon_candidates: Vec<SessionIconCandidate> = Vec::new();
                            let mut session_any_working = false;
                            let mut session_has_unseen = false;
                            if let Some(v) = view {
                                for w in &v.windows {
                                    let win_is_active = active_wid_for_session
                                        .map(|aid| aid == w.window_id)
                                        .unwrap_or(false);
                                    let win_focused_bid = if is_sel && win_is_active {
                                        self.focused_block_id
                                            .as_deref()
                                            .or(w.focused_block_id.as_deref())
                                    } else {
                                        w.focused_block_id.as_deref()
                                    };
                                    let blocks = w.terminal_blocks();
                                    let single = blocks.len() == 1;
                                    for b in blocks {
                                        let meta = host.blocks.get(&b.block_id);
                                        let mut block_unseen = false;
                                        if let Some(m) = meta {
                                            if m.top_status().map(|s| s.state.as_str()) == Some("working") {
                                                session_any_working = true;
                                            }
                                            let viewing_this = is_sel
                                                && win_is_active
                                                && self.focused_block_id.as_deref() == Some(b.block_id.as_str());
                                            if m.unseen && !viewing_this {
                                                session_has_unseen = true;
                                                block_unseen = true;
                                            }
                                        }
                                        let st = meta.and_then(|m| m.primary_status());
                                        let status_priority = match st.map(|s| s.state.as_str()) {
                                            Some("blocked") => 5,
                                            Some("error") => 4,
                                            Some("working") => 3,
                                            _ if block_unseen => 2,
                                            Some("done" | "idle") => 1,
                                            _ => 0,
                                        };
                                        let last_activity_ms = meta
                                            .map(|m| m.status_updated_ms().max(m.last_activity_ms))
                                            .unwrap_or(0);
                                        let is_active = win_is_active
                                            && (single || win_focused_bid == Some(b.block_id.as_str()));
                                        session_icon_candidates.push(SessionIconCandidate {
                                            program: program_name(meta),
                                            status_priority,
                                            last_activity_ms,
                                            is_active,
                                        });
                                    }
                                }
                            }
                            let session_icon_badge =
                                resolve_icon_status_kind(top_state.as_deref(), session_has_unseen);
                            let sel_pill_bg = if t.dark { t.sidebar_active } else { t.tab_active_bg };
                            let label = if session.label.trim().is_empty() {
                                "Default".to_string()
                            } else {
                                session.label.clone()
                            };
                            let subtitle = {
                                let progs: Vec<String> = metas
                                    .iter()
                                    .map(|m| display_program(Some(m)))
                                    .filter(|s| !s.is_empty())
                                    .take(2)
                                    .collect();
                                if !progs.is_empty() {
                                    progs.join(" · ")
                                } else {
                                    metas
                                        .first()
                                        .and_then(|m| pretty_path(m.pwd.as_deref()))
                                        .unwrap_or_default()
                                }
                            };

                            let drag_payload = DragSession {
                                host_id: hid.clone(),
                                session_id: sid.clone(),
                                label: label.clone(),
                            };
                            let hid_click = hid.clone();
                            let sid_click = sid.clone();
                            let hid_ctx = hid.clone();
                            let sid_ctx = sid.clone();
                            let lbl_ctx = label.clone();
                            let hid_drop = hid.clone();
                            let sid_drop = sid.clone();
                            let sids_drop = session_ids.clone();
                            let sids_chk = session_ids.clone();
                            let hid_check = hid.clone();
                            let sid_check = sid.clone();
                            let ctx_git_repo: Option<(String, String)> = host
                                .session_git_repos(&sid)
                                .first()
                                .map(|r| (r.repo_root.clone(), r.repo_name.clone()));
                            let is_entering = self.entering_sessions.contains(&(hid.clone(), sid.clone()));
                            let drag_sub = lang.pick("Drop to reorder session", "拖动以调整会话顺序");

                            let sync_tag = session.sync_tag.clone();
                            let row = div()
                                .id(SharedString::from(format!("sess-{hid}-{sid}")))
                                .h(px(32.0))
                                .my(px(2.0))
                                .px(px(10.0))
                                .rounded(px(999.0))
                                .border_1()
                                .when(is_sel, |el| {
                                    el.bg(rgb(sel_pill_bg))
                                        .border_color(rgb(t.border_subtle))
                                        .shadow_xs()
                                })
                                .when(!is_sel, |el| {
                                    el.border_color(rgba(0x00000000))
                                        .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                })
                                .when(!subtitle.is_empty(), |el| {
                                    el.tooltip(hover_tooltip(subtitle, None, t))
                                })
                                .cursor_pointer()
                                .flex()
                                .items_center()
                                .gap(px(8.0))
                                .on_drag(drag_payload, move |drag, _, _, cx| {
                                    cx.new(|_| DragGhostView {
                                        title: drag.label.clone().into(),
                                        subtitle: drag_sub.into(),
                                        program: None,
                                        theme: t,
                                    })
                                })
                                .drag_over::<DragSession>(move |style, drag, _, _| {
                                    if drag.host_id == hid_check && drag.session_id != sid_check {
                                        if should_insert_after(&sids_chk, &drag.session_id, &sid_check) {
                                            style.border_b_2().border_color(rgb(t.accent))
                                        } else {
                                            style.border_t_2().border_color(rgb(t.accent))
                                        }
                                    } else {
                                        style
                                    }
                                })
                                .on_drop(cx.listener(move |this, drag: &DragSession, _, _| {
                                    if drag.host_id != hid_drop || drag.session_id == sid_drop {
                                        return;
                                    }
                                    if let Some(before) = compute_smart_reorder_before(&sids_drop, &drag.session_id, &sid_drop) {
                                        this.backend.send(HostCommand::MoveSession {
                                            host_id: hid_drop.clone(),
                                            session_id: drag.session_id.clone(),
                                            before_session_id: before,
                                        });
                                    }
                                }))
                                .on_mouse_down(
                                    MouseButton::Right,
                                    cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                                        cx.stop_propagation();
                                        this.open_context_menu(
                                            ev.position,
                                            ContextMenuKind::Session {
                                                host_id: hid_ctx.clone(),
                                                session_id: sid_ctx.clone(),
                                                current_label: lbl_ctx.clone(),
                                                git_repo: ctx_git_repo.clone(),
                                            },
                                            cx,
                                        );
                                    }),
                                )
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.select_session(hid_click.clone(), sid_click.clone(), cx);
                                }))
                                .child(vertical_session_badges(
                                    &session_icon_candidates,
                                    &t,
                                    session_icon_badge,
                                ))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.0))
                                        .overflow_hidden()
                                        .text_size(px(12.5))
                                        .font_weight(if is_sel { FontWeight::MEDIUM } else { FontWeight::NORMAL })
                                        .text_color(rgb(if is_sel { t.text } else { t.text_dim }))
                                        .truncate()
                                        .child(label),
                                )
                                .when_some(sync_tag, |el, tag| {
                                    el.child(
                                        div()
                                            .flex_shrink_0()
                                            .h(px(15.0))
                                            .px(px(4.5))
                                            .rounded(px(4.0))
                                            .bg(if is_sel {
                                                rgba((t.accent << 8) | 0x24)
                                            } else {
                                                rgba((t.accent << 8) | 0x14)
                                            })
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .text_size(px(9.0))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(rgb(t.accent))
                                            .opacity(0.88)
                                            .child(tag),
                                    )
                                })
                                .when(session_any_working, |el| {
                                    let dots = div()
                                        .flex_shrink_0()
                                        .w(px(16.0))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .text_size(px(11.0))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(rgb(t.working))
                                        .child("···");
                                    if window_active {
                                        el.child(dots.with_animation(
                                            SharedString::from(format!("work-pulse-{hid}-{sid}")),
                                            Animation::new(Duration::from_millis(1200)).repeat(),
                                            |el, delta| {
                                                let alpha = 0.35 + 0.65 * (delta * std::f32::consts::TAU).sin().abs();
                                                el.opacity(alpha)
                                            },
                                        ))
                                    } else {
                                        el.child(dots.opacity(0.65))
                                    }
                                })
                                .when(win_count > 0, |el| {
                                    el.child(
                                        div()
                                            .flex_shrink_0()
                                            .min_w(px(24.0))
                                            .h(px(18.0))
                                            .px(px(5.0))
                                            .rounded(px(99.0))
                                            .bg(rgb(if is_sel { t.sidebar_bg } else { t.sidebar_hover }))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .text_size(px(10.0))
                                            .text_color(rgb(t.text_faint))
                                            .child(format!("{win_count}")),
                                    )
                                });

                            if is_entering {
                                div()
                                    .overflow_hidden()
                                    .child(row)
                                    .with_animation(
                                        SharedString::from(format!("sess-in-{hid}-{sid}")),
                                        Animation::new(Duration::from_millis(200)).with_easing(ease_out_quint()),
                                        |el, d| el.max_h(px(36.0 * d)).opacity(d),
                                    )
                                    .into_any_element()
                            } else {
                                row.into_any_element()
                            }
                        }))
                        // Smoothly collapsing ghost rows for recently removed sessions
                        .when(!has_filter_query && !is_collapsed && !is_collapsing, |el| {
                            el.children(
                                self.exiting_sessions
                                    .iter()
                                    .filter(|e| e.host_id == hid)
                                    .cloned()
                                    .map(|ex| {
                                        div()
                                            .overflow_hidden()
                                            .child(
                                                div()
                                                    .h(px(32.0))
                                                    .my(px(2.0))
                                                    .px(px(10.0))
                                                    .rounded(px(999.0))
                                                    .flex()
                                                    .items_center()
                                                    .gap(px(8.0))
                                                    .child(program_badge("", &t))
                                                    .child(
                                                        div()
                                                            .text_size(px(12.5))
                                                            .text_color(rgb(t.text_dim))
                                                            .truncate()
                                                            .child(ex.label),
                                                    ),
                                            )
                                            .with_animation(
                                                SharedString::from(format!("sess-out-{}-{}", ex.host_id, ex.session_id)),
                                                Animation::new(Duration::from_millis(180)).with_easing(ease_out_quint()),
                                                |el, d| el.max_h(px(36.0 * (1.0 - d))).opacity(1.0 - d),
                                            )
                                    }),
                            )
                        })
                        // Trailing drop zone so a session can always be dragged directly to the very end
                        .when(!has_filter_query && host.sessions.len() > 1, |el| {
                            el.child(
                                div()
                                    .id(SharedString::from(format!("sess-end-{hid}")))
                                    .h(px(3.0))
                                    .w_full()
                                    .rounded(px(2.0))
                                    .drag_over::<DragSession>(move |style, drag, _, _| {
                                        if drag.host_id == hid_end_chk {
                                            style.border_t_2().border_color(rgb(t.accent))
                                        } else {
                                            style
                                        }
                                    })
                                    .on_drop(cx.listener(move |this, drag: &DragSession, _, _| {
                                        if drag.host_id == hid_end_drop {
                                            this.backend.send(HostCommand::MoveSession {
                                                host_id: hid_end_drop.clone(),
                                                session_id: drag.session_id.clone(),
                                                before_session_id: None,
                                            });
                                        }
                                    })),
                            )
                        });

                    let animated_sessions: Option<AnyElement> = if is_collapsed && !is_collapsing {
                        None
                    } else if is_collapsing {
                        Some(
                            div()
                                .overflow_hidden()
                                .child(session_rows_el)
                                .with_animation(
                                    SharedString::from(format!("host-collapse-{hid}-{expand_gen}")),
                                    Animation::new(Duration::from_millis(190)).with_easing(ease_out_quint()),
                                    move |el, d| el.max_h(px(est_list_h * (1.0 - d))).opacity(1.0 - d),
                                )
                                .into_any_element(),
                        )
                    } else if expand_gen > 0 && !has_filter_query {
                        Some(
                            div()
                                .overflow_hidden()
                                .child(session_rows_el)
                                .with_animation(
                                    SharedString::from(format!("host-expand-{hid}-{expand_gen}")),
                                    Animation::new(Duration::from_millis(210)).with_easing(ease_out_quint()),
                                    move |el, d| el.max_h(px(est_list_h * d)).opacity(d),
                                )
                                .into_any_element(),
                        )
                    } else {
                        Some(session_rows_el.into_any_element())
                    };

                    div()
                        .flex()
                        .flex_col()
                        .when(idx > 0, |el| el.mt(px(5.0)))
                        .child(
                            div()
                                .id(SharedString::from(format!("host-row-{hid}")))
                                .group(host_group.clone())
                                .h(px(26.0))
                                .pl(px(11.0))
                                .pr(px(8.0))
                                .rounded(px(8.0))
                                .cursor_pointer()
                                .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.toggle_host_collapsed(hid_toggle.clone(), cx);
                                }))
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.0))
                                        .flex()
                                        .items_center()
                                        .gap(px(8.0))
                                        .overflow_hidden()
                                        .child(
                                            div()
                                                .w(px(28.0))
                                                .flex_shrink_0()
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .child(host_icon_el),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(12.0))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(rgb(t.text_dim))
                                                .truncate()
                                                .child(host.config.label.clone()),
                                        )
                                        .when(host.config.backend == HostBackend::HerdrCore, |el| {
                                            el.child(
                                                div()
                                                    .flex_shrink_0()
                                                    .px(px(5.0))
                                                    .py(px(0.5))
                                                    .rounded(px(4.0))
                                                    .bg(rgb(t.sidebar_hover))
                                                    .text_size(px(9.5))
                                                    .text_color(rgb(t.accent))
                                                    .child("hc"),
                                            )
                                        })
                                        .when((is_collapsed || is_collapsing) && collapsed_session_count > 0, |el| {
                                            el.child(
                                                div()
                                                    .flex_shrink_0()
                                                    .px(px(5.0))
                                                    .py(px(0.5))
                                                    .rounded(px(99.0))
                                                    .bg(rgb(t.sidebar_hover))
                                                    .text_size(px(9.5))
                                                    .text_color(rgb(t.text_faint))
                                                    .child(format!("{collapsed_session_count}")),
                                            )
                                        }),
                                )
                                .child({
                                    let hid_btn = hid.clone();
                                    let is_online = host.status == ConnStatus::Online;
                                    let tip_text = if is_online {
                                        format!(
                                            "{} ({host_lbl_tip})",
                                            lang.pick("New Session", "新建会话")
                                        )
                                    } else {
                                        format!(
                                            "{} ({host_lbl_tip})",
                                            lang.pick("Reconnect", "重新连接")
                                        )
                                    };
                                    div()
                                        .id(SharedString::from(format!("host-act-{hid}")))
                                        .flex_shrink_0()
                                        .w(px(22.0))
                                        .h(px(22.0))
                                        .rounded(px(6.0))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .cursor_pointer()
                                        .when(is_online, |el| {
                                            el.opacity(0.0)
                                                .group_hover(host_group.clone(), |s| s.opacity(1.0))
                                        })
                                        .hover(move |s| s.bg(rgb(t.sidebar_active)))
                                        .tooltip(hover_tooltip(tip_text, None, t))
                                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            if is_online {
                                                this.expand_host(hid_btn.clone(), cx);
                                                let shell = this.default_shell_for_host(&hid_btn);
                                                this.pending_focus_new_session = Some(hid_btn.clone());
                                                this.backend.send(HostCommand::NewSession {
                                                    host_id: hid_btn.clone(),
                                                    label: None,
                                                    shell,
                                                });
                                            } else {
                                                this.backend.send(HostCommand::Reconnect {
                                                    host_id: hid_btn.clone(),
                                                });
                                            }
                                        }))
                                        .child(if is_online {
                                            icon_plus(t.text_faint, 13.0).into_any_element()
                                        } else {
                                            icon_refresh(t.text_faint, 12.5).into_any_element()
                                        })
                                }),
                        )
                        .when_some(animated_sessions, |el, s| el.child(s))
                }))
                .into_any_element(),
        };

        let inner = div()
            .id("sidebar-inner")
            .w(px(SIDEBAR_WIDTH))
            .h_full()
            .flex_shrink_0()
            .flex()
            .flex_col()
            // Top bar matching Rex.app button placement:
            // macOS:         [traffic lights] [sidebar]        [eye] [branch] [⌘]
            // Windows/Linux: [dino] [sidebar]                  [eye] [branch] [⌘]
            .child(
                div()
                    .h(px(42.0))
                    .pl(px(if cfg!(target_os = "macos") && !is_fullscreen {
                        78.0
                    } else if cfg!(target_os = "macos") {
                        12.0
                    } else {
                        10.0
                    }))
                    .pr(px(0.0))
                    .flex()
                    .items_center()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .when(!cfg!(target_os = "macos"), |el| {
                                el.child(self.render_dino_menu_button("dino-app-menu-in", cx))
                            })
                            .child(
                                div()
                                    .id("sidebar-toggle-in")
                                    .w(px(26.0))
                                    .h(px(26.0))
                                    .rounded(px(7.0))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                    .tooltip(hover_tooltip(
                                        lang.pick("Hide Sidebar", "隐藏侧边栏"),
                                        sc_sidebar,
                                        t,
                                    ))
                                    .on_click(cx.listener(|this, _, _, cx| this.toggle_sidebar(cx)))
                                    .child(icon_sidebar(t.text_dim)),
                            ),
                    )
                    // Dedicated non-interactive drag spacer (never wraps buttons so Windows WM_NCHITTEST won't swallow clicks)
                    .child(self.window_drag_spacer(cx))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(2.0))
                            .child(
                                // Eye icon: opens the Waiting / Needs-Attention agents popover across all hosts,
                                // or stays highlighted when pinned to the sidebar (click to unpin back to Sessions).
                                div()
                                    .id("eye-waiting-btn")
                                    .relative()
                                    .w(px(26.0))
                                    .h(px(26.0))
                                    .rounded(px(7.0))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .when(eye_pinned, |el| {
                                        el.bg(rgba(t.accent_soft))
                                            .border_1()
                                            .border_color(pinned_border)
                                    })
                                    .when(!eye_pinned && waiting_open, |el| {
                                        el.bg(rgb(t.sidebar_active))
                                    })
                                    .cursor_pointer()
                                    .hover(move |s| {
                                        if eye_pinned {
                                            s.bg(rgba((t.accent << 8) | if t.dark { 0x42 } else { 0x2E }))
                                        } else {
                                            s.bg(rgb(t.sidebar_hover))
                                        }
                                    })
                                    .tooltip(hover_tooltip(
                                        if eye_pinned {
                                            lang.pick(
                                                "Unpin Activity (back to Sessions)",
                                                "取消固定活动面板（返回会话列表）",
                                            )
                                        } else {
                                            lang.pick("Waiting & Activity", "等待与运行状态")
                                        },
                                        sc_waiting,
                                        t,
                                    ))
                                    .on_click(cx.listener(|this, _, _, cx| this.toggle_waiting_popover(cx)))
                                    .child(icon_eye(if waiting_open || eye_pinned { t.accent } else { t.text_dim }))
                                    .when(has_waiting || any_active_agent, |el| {
                                        el.child(
                                            div()
                                                .absolute()
                                                .top(px(4.0))
                                                .right(px(4.0))
                                                .w(px(5.5))
                                                .h(px(5.5))
                                                .rounded(px(99.0))
                                                .bg(rgb(if has_waiting { t.blocked } else { t.accent })),
                                        )
                                    }),
                            )
                            .child(
                                // Git Branch icon: opens overview of all Git projects & worktrees across hosts,
                                // or stays highlighted when pinned to the sidebar (click to unpin back to Sessions).
                                div()
                                    .id("git-repos-btn")
                                    .relative()
                                    .w(px(26.0))
                                    .h(px(26.0))
                                    .rounded(px(7.0))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .when(git_pinned, |el| {
                                        el.bg(rgba(t.accent_soft))
                                            .border_1()
                                            .border_color(pinned_border)
                                    })
                                    .when(!git_pinned && git_popover_open, |el| {
                                        el.bg(rgb(t.sidebar_active))
                                    })
                                    .cursor_pointer()
                                    .hover(move |s| {
                                        if git_pinned {
                                            s.bg(rgba((t.accent << 8) | if t.dark { 0x42 } else { 0x2E }))
                                        } else {
                                            s.bg(rgb(t.sidebar_hover))
                                        }
                                    })
                                    .tooltip(hover_tooltip(
                                        if git_pinned {
                                            lang.pick(
                                                "Unpin Git Projects (back to Sessions)",
                                                "取消固定 Git 面板（返回会话列表）",
                                            )
                                        } else {
                                            lang.pick("Git Projects & Branches", "Git 工程与分支")
                                        },
                                        if git_pinned || has_git_repos {
                                            None
                                        } else {
                                            Some(lang.pick("No Git repos detected yet", "暂未检测到 Git 工程").to_string())
                                        },
                                        t,
                                    ))
                                    .on_click(cx.listener(|this, _, _, cx| this.toggle_git_popover(cx)))
                                    .child(icon_git_branch(
                                        if git_popover_open || git_pinned { t.accent } else { t.text_dim },
                                        14.5,
                                    )),
                            )
                            .child(
                                // ⌘ Command icon: opens Rex-style Action Menu with direct inline shortcut editing
                                div()
                                    .id("top-action-menu")
                                    .w(px(26.0))
                                    .h(px(26.0))
                                    .rounded(px(7.0))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .when(action_menu_open, |el| el.bg(rgb(t.sidebar_active)))
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                    .tooltip(hover_tooltip(
                                        lang.pick("Action Menu & Shortcuts", "操作菜单与快捷键"),
                                        sc_action,
                                        t,
                                    ))
                                    .on_click(cx.listener(|this, _, _, cx| this.open_action_menu(cx)))
                                    .child(icon_command(if action_menu_open { t.accent } else { t.text_dim })),
                            ),
                    ),
            )
            // Main sidebar area: Hosts → Sessions list OR pinned Activity / Git panel
            .child(main_sidebar_body)
            // Bottom bar (Rex-style): [Filter area -> fades in/out on hover of filter area only]   [Update?] [Hosts] [Settings]
            .child(
                div()
                    .id("sidebar-footer")
                    .h(px(40.0))
                    .pl(px(10.0))
                    .pr(px(4.0))
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    // Left filter area: Filter icon button is ALWAYS visible; hovering the filter area
                    // smoothly fades the Rex-style pill shell & text input in/out around it with zero icon shift.
                    .child({
                        let pill_bg = if t.dark {
                            rgba((t.pane_bg << 8) | 0xD8)
                        } else {
                            rgba(0x0000000D)
                        };
                        let pill_and_input = div()
                            .id("sidebar-filter-bar")
                            .size_full()
                            .pl(px(29.0))
                            .pr(px(8.0))
                            .rounded(px(999.0))
                            .bg(pill_bg)
                            .border_1()
                            .border_color(if filter_focused || has_filter_query {
                                rgb(t.accent)
                            } else {
                                rgb(t.border_subtle)
                            })
                            .flex()
                            .items_center()
                            .gap(px(4.0))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .child(self.sidebar_filter_input.clone()),
                            )
                            .when(has_filter_query, |row| {
                                row.child(
                                    div()
                                        .id("sidebar-filter-clear")
                                        .flex_shrink_0()
                                        .w(px(16.0))
                                        .h(px(16.0))
                                        .rounded(px(999.0))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .cursor_pointer()
                                        .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                            cx.stop_propagation();
                                        })
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.clear_sidebar_filter(cx);
                                        }))
                                        .child(icon_close(t.text_dim, 9.0)),
                                )
                            });

                        let animated_pill: AnyElement = if filter_anim_gen == 0 {
                            pill_and_input
                                .opacity(if show_filter_bar { 1.0 } else { 0.0 })
                                .into_any_element()
                        } else {
                            let anim_id = SharedString::from(format!(
                                "sidebar-filter-fade-{filter_anim_gen}"
                            ));
                            pill_and_input
                                .with_animation(
                                    anim_id,
                                    Animation::new(Duration::from_millis(180))
                                        .with_easing(ease_out_quint()),
                                    move |el, delta| {
                                        let alpha = if show_filter_bar {
                                            delta
                                        } else {
                                            1.0 - delta
                                        };
                                        el.opacity(alpha)
                                    },
                                )
                                .into_any_element()
                        };

                        div()
                            .id("sidebar-filter-area")
                            .flex_1()
                            .min_w(px(0.0))
                            .h_full()
                            .flex()
                            .items_center()
                            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                                if this.sidebar_filter_hovered != *hovered {
                                    this.sidebar_filter_hovered = *hovered;
                                    cx.notify();
                                }
                            }))
                            .child(
                                div()
                                    .relative()
                                    .w_full()
                                    .h(px(28.0))
                                    .child(animated_pill)
                                    // Always-visible Filter button anchored at exact same x as the pill's leading icon
                                    .child(
                                        div()
                                            .id("footer-filter-btn")
                                            .absolute()
                                            .left(px(2.5))
                                            .top(px(1.0))
                                            .w(px(26.0))
                                            .h(px(26.0))
                                            .rounded(px(999.0))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .cursor_pointer()
                                            .when(!show_filter_bar, |el| {
                                                el.hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                            })
                                            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                                cx.stop_propagation();
                                            })
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.sidebar_filter_hovered = true;
                                                let focus = this
                                                    .sidebar_filter_input
                                                    .read(cx)
                                                    .focus_handle
                                                    .clone();
                                                window.focus(&focus, cx);
                                                cx.notify();
                                            }))
                                            .child(icon_filter(
                                                if filter_focused || has_filter_query {
                                                    t.accent
                                                } else {
                                                    t.text_dim
                                                },
                                                15.0,
                                            )),
                                    ),
                            )
                    })
                    // Right side: optional update badge + Hosts (globe) + Settings (gear at the far right)
                    .child(
                        div()
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .gap(px(2.0))
                            .when_some(
                                match &self.update_status {
                                    UpdateStatus::Available(u) => Some(u.version.clone()),
                                    _ => None,
                                },
                                |slot, ver| {
                                    slot.child(
                                        div()
                                            .id("footer-update-badge")
                                            .mr(px(2.0))
                                            .px(px(6.0))
                                            .py(px(2.0))
                                            .rounded(px(999.0))
                                            .bg(rgba(t.accent_soft))
                                            .border_1()
                                            .border_color(rgb(t.accent))
                                            .text_size(px(10.0))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(rgb(t.accent))
                                            .cursor_pointer()
                                            .hover(move |s| {
                                                s.bg(rgb(t.accent)).text_color(rgb(0xFFFFFF))
                                            })
                                            .tooltip(hover_tooltip(
                                                lang.pick(
                                                    "Update available — click to install",
                                                    "有新版本可用，点击更新",
                                                ),
                                                None,
                                                t,
                                            ))
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.open_settings(SettingsTab::General, window, cx);
                                            }))
                                            .child(format!("↑ v{ver}")),
                                    )
                                },
                            )
                            .child(
                                div()
                                    .id("footer-hosts")
                                    .flex_shrink_0()
                                    .w(px(26.0))
                                    .h(px(26.0))
                                    .rounded(px(7.0))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                    .tooltip(hover_tooltip(
                                        lang.pick("Manage Hosts", "管理主机"),
                                        sc_hosts,
                                        t,
                                    ))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.open_settings(SettingsTab::Hosts, window, cx);
                                    }))
                                    .child(icon_globe(t.text_dim, 14.5)),
                            )
                            .child(
                                div()
                                    .id("footer-settings")
                                    .flex_shrink_0()
                                    .w(px(26.0))
                                    .h(px(26.0))
                                    .rounded(px(7.0))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                    .tooltip(hover_tooltip(
                                        lang.pick("Settings", "设置"),
                                        sc_settings,
                                        t,
                                    ))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.open_settings(SettingsTab::General, window, cx);
                                    }))
                                    .child(icon_settings(t.text_dim)),
                            ),
                    ),
            );

        div()
            .h_full()
            .overflow_hidden()
            .child(inner)
            .with_animation(
                anim_id,
                Animation::new(Duration::from_millis(180)).with_easing(ease_out_quint()),
                move |el, delta| {
                    let w = if target_open {
                        SIDEBAR_WIDTH * delta
                    } else {
                        SIDEBAR_WIDTH * (1.0 - delta)
                    };
                    el.w(px(w))
                },
            )
    }

    // ---- Level 2: Modern Rounded Horizontal Tab Bar ----

    fn render_tab_bar(
        &self,
        host: &HostSnapshot,
        session: &SessionSummary,
        windows: &[WindowView],
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let t = self.theme;
        let lang = self.lang();
        let sc_sidebar = self.shortcut_hint(AppAction::ToggleSidebar);
        let sc_new_tab = self.shortcut_hint(AppAction::NewTab);
        let sc_new_float = self.shortcut_hint(AppAction::NewFloatingPane);
        let sc_close_tab = self.shortcut_hint(AppAction::CloseTab);
        let hid = host.config.id.clone();
        let sid = session.session_id.clone();
        let sel_wid = self.selected_window_id.clone();
        let ordered_wids: Vec<String> = windows.iter().map(|w| w.window_id.clone()).collect();
        let need_left_traffic_pad = !self.sidebar_open && cfg!(target_os = "macos") && !window.is_fullscreen();
        let is_windows = cfg!(target_os = "windows")
            || (cfg!(target_os = "linux")
                && matches!(window.window_decorations(), gpui::Decorations::Client { .. }));
        let is_maximized = window.is_maximized();
        let window_active = window.is_window_active();
        let shell_picker_open = self.shell_picker_open;
        let hov_wid = self.hovered_tab_id.clone();

        // Rex-style unified capsule tab bar colors over frosted glass backdrop:
        // Light themes: translucent frosted trough with crisp white raised active pill (#FFFFFF).
        // Dark themes: dark translucent trough with raised lighter active pill (sidebar_active).
        let track_bg_rgb = if t.dark { t.pane_bg } else { t.sidebar_hover };
        let track_bg = if t.dark {
            rgba((track_bg_rgb << 8) | 0xA8)
        } else {
            rgba((track_bg_rgb << 8) | 0xB0)
        };
        let track_border = if t.dark {
            rgba(0xFFFFFF16)
        } else {
            rgba((t.border << 8) | 0x70)
        };
        let active_pill_bg = if t.dark { t.sidebar_active } else { t.tab_active_bg };
        let active_pill_border = if t.dark {
            rgba(0xFFFFFF1C)
        } else {
            rgba((t.border << 8) | 0xA8)
        };
        let hover_pill_bg = if t.dark {
            rgba(0xFFFFFF10)
        } else {
            rgba(0x0000000A)
        };
        let sep_color = if t.dark {
            rgba(0xFFFFFF20)
        } else {
            rgba(0x00000022)
        };

        const TAB_MAX_W: f32 = 216.0;
        const TAB_MIN_W: f32 = 108.0;
        const SEP_W: f32 = 1.0;
        const TRACK_PAD: f32 = 2.5;

        let exiting_for_session: Vec<ExitingTab> = self
            .exiting_tabs
            .iter()
            .filter(|et| et.host_id == hid && et.session_id == sid)
            .cloned()
            .collect();
        let has_capsule = !windows.is_empty() || !exiting_for_session.is_empty();
        let tab_count = windows.len() + exiting_for_session.len();
        let sep_count = windows.len().saturating_sub(1);
        // Outer capsule grows with tab count up to `TAB_MAX_W` per tab, then shrinks uniformly
        // down to `TAB_MIN_W` per tab before horizontal scrolling engages.
        let ideal_track_w = tab_count as f32 * TAB_MAX_W
            + sep_count as f32 * SEP_W
            + TRACK_PAD * 2.0
            + 2.0;

        div()
            .h(px(42.0))
            .w_full()
            .pl(px(if need_left_traffic_pad { 78.0 } else { 10.0 }))
            .pr(px(if is_windows { 0.0 } else { 10.0 }))
            .flex()
            .items_center()
            .gap(px(6.0))
            .when(!self.sidebar_open, |el| {
                el.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .mr(px(2.0))
                        .when(!cfg!(target_os = "macos"), |row| {
                            row.child(self.render_dino_menu_button("dino-app-menu-out", cx))
                        })
                        .child(
                            div()
                                .id("sidebar-toggle-out")
                                .w(px(26.0))
                                .h(px(26.0))
                                .rounded(px(7.0))
                                .flex()
                                .items_center()
                                .justify_center()
                                .cursor_pointer()
                                .hover(move |s| s.bg(rgb(t.tab_hover_bg)))
                                .tooltip(hover_tooltip(
                                    lang.pick("Show Sidebar", "显示侧边栏"),
                                    sc_sidebar,
                                    t,
                                ))
                                .on_click(cx.listener(|this, _, _, cx| this.toggle_sidebar(cx)))
                                .child(icon_sidebar(t.text_dim)),
                        ),
                )
            })
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .h_full()
                    .flex()
                    .items_center()
                    .when(has_capsule, |el| {
                        el.child(
                            div()
                                .h(px(34.0))
                                .w(px(ideal_track_w))
                                .max_w_full()
                                .min_w(px(0.0))
                                .flex_shrink(1.0)
                                .p(px(TRACK_PAD))
                                .rounded(px(999.0))
                                .bg(track_bg)
                                .border_1()
                                .border_color(track_border)
                                .overflow_hidden()
                                .child(
                                    div()
                                        .id("horizontal-tabs")
                                        .size_full()
                                        .rounded(px(999.0))
                                        .overflow_x_scroll()
                                        .track_scroll(&self.tab_scroll_handle)
                                        .flex()
                                        .items_center()
                                        .children(windows.iter().enumerate().flat_map(|(idx, w)| {
                                            let wid = w.window_id.clone();
                                            let is_sel = sel_wid.as_deref() == Some(wid.as_str());
                                            let is_hov = hov_wid.as_deref() == Some(wid.as_str());
                                            let prev_is_sel = idx > 0
                                                && sel_wid.as_deref() == Some(windows[idx - 1].window_id.as_str());
                                            let prev_is_hov = idx > 0
                                                && hov_wid.as_deref() == Some(windows[idx - 1].window_id.as_str());
                                            let show_sep = idx > 0 && !is_sel && !prev_is_sel && !is_hov && !prev_is_hov;

                                            let rep_bid = representative_block(w, &host.blocks);
                                            let meta = rep_bid.as_deref().and_then(|id| host.blocks.get(id));
                                            let prog = program_name(meta);
                                            let title = window_title(w, meta);
                                            let (tab_primary, tab_subtitle) = split_window_title_parts(w, meta);
                                            let term_blocks = w.terminal_blocks();
                                            let pane_count = term_blocks.len();
                                            let mut pane_programs: Vec<String> = Vec::with_capacity(pane_count);
                                            if let Some(ref rbid) = rep_bid {
                                                pane_programs.push(program_name(host.blocks.get(rbid)));
                                            }
                                            for b in &term_blocks {
                                                if rep_bid.as_deref() != Some(b.block_id.as_str()) {
                                                    pane_programs.push(program_name(host.blocks.get(&b.block_id)));
                                                }
                                            }
                                            let tab_ring = if is_sel { active_pill_bg } else { track_bg_rgb };
                                            let mut tab_top_state: Option<String> = None;
                                            let mut tab_top_rank = 0u8;
                                            let mut tab_any_working = false;
                                            let mut tab_has_unseen = false;
                                            for b in &term_blocks {
                                                if let Some(m) = host.blocks.get(&b.block_id) {
                                                    if let Some(st) = m.top_status() {
                                                        if st.state == "working" {
                                                            tab_any_working = true;
                                                        }
                                                        let r = status_rank(&st.state);
                                                        if r > tab_top_rank {
                                                            tab_top_rank = r;
                                                            tab_top_state = Some(st.state.clone());
                                                        }
                                                    }
                                                    let viewing_this = is_sel
                                                        && self.focused_block_id.as_deref() == Some(b.block_id.as_str());
                                                    if m.unseen && !viewing_this {
                                                        tab_has_unseen = true;
                                                    }
                                                }
                                            }
                                            let tab_icon_badge =
                                                resolve_icon_status_kind(tab_top_state.as_deref(), tab_has_unseen);

                                            let drag_tab = DragTab {
                                                host_id: hid.clone(),
                                                session_id: sid.clone(),
                                                window_id: wid.clone(),
                                                title: title.clone(),
                                                program: prog.clone(),
                                            };

                                            let wid_sel = wid.clone();
                                            let wid_hov = wid.clone();
                                            let wid_close = wid.clone();
                                            let hid_close = hid.clone();
                                            let sid_close = sid.clone();

                                            let hid_tab_chk = hid.clone();
                                            let sid_tab_chk = sid.clone();
                                            let wid_tab_chk = wid.clone();
                                            let wids_chk = ordered_wids.clone();
                                            let hid_tab_drop = hid.clone();
                                            let sid_tab_drop = sid.clone();
                                            let wid_tab_drop = wid.clone();
                                            let wids_drop = ordered_wids.clone();
                                            let hid_tab_ctx = hid.clone();
                                            let sid_tab_ctx = sid.clone();
                                            let wid_tab_ctx = wid.clone();
                                            let tab_custom_lbl = custom_window_label(w).unwrap_or("").to_string();
                                            let title_ctx = title.clone();
                                            let prog_ctx = prog.clone();
                                            let tab_drag_sub = lang.pick("Drop onto another tab to reorder", "拖到其他标签页或 + 以调整顺序");

                                            let hid_pane_chk = hid.clone();
                                            let sid_pane_chk = sid.clone();
                                            let wid_pane_chk = wid.clone();
                                            let hid_pane_drop = hid.clone();
                                            let sid_pane_drop = sid.clone();
                                            let wid_pane_drop = wid.clone();
                                            let anchor_bid = rep_bid.clone();
                                            let title_close = title.clone();
                                            let prog_close = prog.clone();
                                            let is_entering_tab = self
                                                .entering_windows
                                                .contains(&(hid.clone(), wid.clone()));
                                            let tab_group = SharedString::from(format!("tab-grp-{wid}"));
                                            let close_chip_bg = if is_sel { active_pill_bg } else { track_bg_rgb };

                                            let mut items: Vec<AnyElement> = Vec::with_capacity(2);
                                            if idx > 0 {
                                                items.push(
                                                    div()
                                                        .w(px(SEP_W))
                                                        .h(px(14.0))
                                                        .flex_shrink_0()
                                                        .rounded(px(1.0))
                                                        .bg(sep_color)
                                                        .opacity(if show_sep { 1.0 } else { 0.0 })
                                                        .into_any_element(),
                                                );
                                            }

                                            let tab_el = div()
                                                .id(SharedString::from(format!("tab-{wid}")))
                                                .group(tab_group.clone())
                                                .relative()
                                                .size_full()
                                                .px(px(10.0))
                                                .rounded(px(999.0))
                                                .overflow_hidden()
                                                .flex()
                                                .items_center()
                                                .gap(px(6.0))
                                                .cursor_pointer()
                                                .when(is_sel, |el| {
                                                    el.bg(rgb(active_pill_bg))
                                                        .border_1()
                                                        .border_color(active_pill_border)
                                                        .shadow_xs()
                                                })
                                                .when(!is_sel, |el| el.hover(move |s| s.bg(hover_pill_bg)))
                                                .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                                                    if *hovered {
                                                        if this.hovered_tab_id.as_deref() != Some(wid_hov.as_str()) {
                                                            this.hovered_tab_id = Some(wid_hov.clone());
                                                            cx.notify();
                                                        }
                                                    } else if this.hovered_tab_id.as_deref() == Some(wid_hov.as_str()) {
                                                        this.hovered_tab_id = None;
                                                        cx.notify();
                                                    }
                                                }))
                                                .on_drag(drag_tab, move |drag, _, _, cx| {
                                                    cx.new(|_| DragGhostView {
                                                        title: drag.title.clone().into(),
                                                        subtitle: tab_drag_sub.into(),
                                                        program: Some(drag.program.clone()),
                                                        theme: t,
                                                    })
                                                })
                                                .on_drop(cx.listener(move |this, drag: &DragTab, _, _| {
                                                    if drag.host_id != hid_tab_drop || drag.session_id != sid_tab_drop || drag.window_id == wid_tab_drop {
                                                        return;
                                                    }
                                                    if let Some(before) = compute_smart_reorder_before(&wids_drop, &drag.window_id, &wid_tab_drop) {
                                                        this.backend.send(HostCommand::MoveWindow {
                                                            host_id: hid_tab_drop.clone(),
                                                            session_id: sid_tab_drop.clone(),
                                                            window_id: drag.window_id.clone(),
                                                            before_window_id: before,
                                                        });
                                                    }
                                                }))
                                                .on_mouse_down(
                                                    MouseButton::Right,
                                                    cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                                                        cx.stop_propagation();
                                                        this.open_context_menu(
                                                            ev.position,
                                                            ContextMenuKind::Tab {
                                                                host_id: hid_tab_ctx.clone(),
                                                                session_id: sid_tab_ctx.clone(),
                                                                window_id: wid_tab_ctx.clone(),
                                                                current_label: tab_custom_lbl.clone(),
                                                                title: title_ctx.clone(),
                                                                program: prog_ctx.clone(),
                                                            },
                                                            cx,
                                                        );
                                                    }),
                                                )
                                                .drag_over::<DragPane>(move |style, drag, _, _| {
                                                    if drag.host_id == hid_pane_chk && drag.session_id == sid_pane_chk && drag.source_window_id != wid_pane_chk {
                                                        style.bg(rgba(t.accent_soft)).border_1().border_color(rgb(t.accent))
                                                    } else {
                                                        style
                                                    }
                                                })
                                                .on_drop(cx.listener(move |this, drag: &DragPane, _, cx| {
                                                    if drag.host_id != hid_pane_drop || drag.session_id != sid_pane_drop || drag.source_window_id == wid_pane_drop {
                                                        return;
                                                    }
                                                    if let Some(anchor) = anchor_bid.clone() {
                                                        if anchor != drag.block_id {
                                                            this.mark_block_moved(hid_pane_drop.clone(), drag.block_id.clone(), cx);
                                                            this.backend.send(HostCommand::MoveBlock {
                                                                host_id: hid_pane_drop.clone(),
                                                                session_id: sid_pane_drop.clone(),
                                                                block_id: drag.block_id.clone(),
                                                                anchor_block_id: anchor,
                                                                direction: "horizontal".into(),
                                                                side: "after".into(),
                                                            });
                                                            this.focus_pane(
                                                                hid_pane_drop.clone(),
                                                                sid_pane_drop.clone(),
                                                                wid_pane_drop.clone(),
                                                                drag.block_id.clone(),
                                                                cx,
                                                            );
                                                        }
                                                    }
                                                }))
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(move |this, _, _, cx| {
                                                        this.select_window(wid_sel.clone(), cx);
                                                    }),
                                                )
                                                .child(stacked_program_badges(
                                                    &pane_programs,
                                                    17.5,
                                                    tab_ring,
                                                    &t,
                                                    true,
                                                    tab_icon_badge,
                                                ))
                                                .child(
                                                    div()
                                                        .flex_1()
                                                        .min_w(px(0.0))
                                                        .overflow_hidden()
                                                        .flex()
                                                        .items_center()
                                                        .gap(px(4.5))
                                                        .child(
                                                            div()
                                                                .when(tab_subtitle.is_some(), |el| el.flex_shrink_0())
                                                                .when(tab_subtitle.is_none(), |el| el.min_w(px(0.0)).truncate())
                                                                .text_size(px(12.0))
                                                                .font_weight(if is_sel {
                                                                    FontWeight::SEMIBOLD
                                                                } else {
                                                                    FontWeight::MEDIUM
                                                                })
                                                                .text_color(rgb(if is_sel { t.text } else { t.text_dim }))
                                                                .child(tab_primary),
                                                        )
                                                        .when_some(tab_subtitle, |el, sub| {
                                                            el.child(
                                                                div()
                                                                    .flex_1()
                                                                    .min_w(px(0.0))
                                                                    .overflow_hidden()
                                                                    .truncate()
                                                                    .text_size(px(12.0))
                                                                    .font_weight(FontWeight::NORMAL)
                                                                    .text_color(rgb(t.text_faint))
                                                                    .child(sub),
                                                            )
                                                        }),
                                                )
                                                .when(pane_count > 4, |el| {
                                                    el.child(
                                                        div()
                                                            .flex_shrink_0()
                                                            .px(px(5.0))
                                                            .py(px(1.0))
                                                            .rounded(px(99.0))
                                                            .bg(rgb(t.sidebar_active))
                                                            .text_size(px(9.5))
                                                            .text_color(rgb(t.accent))
                                                            .child(format!("+{}", pane_count - 4)),
                                                    )
                                                })
                                                .when(tab_any_working, |el| {
                                                    let dots = div()
                                                        .flex_shrink_0()
                                                        .text_size(px(10.5))
                                                        .font_weight(FontWeight::BOLD)
                                                        .text_color(rgb(t.working))
                                                        .child("···");
                                                    if window_active {
                                                        el.child(dots.with_animation(
                                                            SharedString::from(format!("tab-work-pulse-{wid}")),
                                                            Animation::new(Duration::from_millis(1200)).repeat(),
                                                            |el, delta| {
                                                                let alpha = 0.35
                                                                    + 0.65 * (delta * std::f32::consts::TAU).sin().abs();
                                                                el.opacity(alpha)
                                                            },
                                                        ))
                                                    } else {
                                                        el.child(dots.opacity(0.65))
                                                    }
                                                })
                                                .child(
                                                    div()
                                                        .id(SharedString::from(format!("tab-close-{wid}")))
                                                        .absolute()
                                                        .right(px(5.0))
                                                        .top_0()
                                                        .bottom_0()
                                                        .my_auto()
                                                        .w(px(18.0))
                                                        .h(px(18.0))
                                                        .rounded(px(999.0))
                                                        .bg(rgb(close_chip_bg))
                                                        .opacity(0.0)
                                                        .group_hover(tab_group, |s| s.opacity(1.0))
                                                        .flex()
                                                        .items_center()
                                                        .justify_center()
                                                        .hover(move |s| s.bg(rgb(t.sidebar_active)))
                                                        .tooltip(hover_tooltip(
                                                            lang.pick("Close Tab", "关闭标签页"),
                                                            sc_close_tab.clone(),
                                                            t,
                                                        ))
                                                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                                        .on_click(cx.listener(move |this, _, _, cx| {
                                                            cx.stop_propagation();
                                                            this.close_window_animated(
                                                                hid_close.clone(),
                                                                sid_close.clone(),
                                                                wid_close.clone(),
                                                                title_close.clone(),
                                                                prog_close.clone(),
                                                                cx,
                                                            );
                                                        }))
                                                        .child(icon_close(t.text_dim, 10.5)),
                                                );

                                            let slot = div()
                                                .flex_1()
                                                .flex_basis(px(0.0))
                                                .min_w(px(TAB_MIN_W))
                                                .max_w(px(TAB_MAX_W))
                                                .h_full()
                                                .overflow_hidden()
                                                .drag_over::<DragTab>(move |style, drag, _, _| {
                                                    if drag.host_id == hid_tab_chk && drag.session_id == sid_tab_chk && drag.window_id != wid_tab_chk {
                                                        if should_insert_after(&wids_chk, &drag.window_id, &wid_tab_chk) {
                                                            style.border_r_2().border_color(rgb(t.accent))
                                                        } else {
                                                            style.border_l_2().border_color(rgb(t.accent))
                                                        }
                                                    } else {
                                                        style
                                                    }
                                                })
                                                .child(tab_el);

                                            if is_entering_tab {
                                                items.push(
                                                    slot.with_animation(
                                                        SharedString::from(format!("tab-in-{wid}")),
                                                        Animation::new(Duration::from_millis(190)).with_easing(ease_out_quint()),
                                                        |el, d| el.min_w(px(TAB_MIN_W * d)).max_w(px(TAB_MAX_W * d)).opacity(d),
                                                    )
                                                    .into_any_element(),
                                                );
                                            } else {
                                                items.push(slot.into_any_element());
                                            }
                                            items
                                        }))
                                        // Smoothly shrinking ghost tabs for recently closed windows
                                        .children(exiting_for_session.into_iter().map(|ex| {
                                            div()
                                                .h_full()
                                                .overflow_hidden()
                                                .flex_shrink_0()
                                                .child(
                                                    div()
                                                        .h_full()
                                                        .px(px(10.0))
                                                        .rounded(px(999.0))
                                                        .bg(hover_pill_bg)
                                                        .flex()
                                                        .items_center()
                                                        .gap(px(6.0))
                                                        .child(program_badge(&ex.program, &t))
                                                        .child(
                                                            div()
                                                                .max_w(px(140.0))
                                                                .text_size(px(12.0))
                                                                .text_color(rgb(t.text_dim))
                                                                .truncate()
                                                                .child(ex.title),
                                                        ),
                                                )
                                                .with_animation(
                                                    SharedString::from(format!("tab-out-{}", ex.window_id)),
                                                    Animation::new(Duration::from_millis(160)).with_easing(ease_out_quint()),
                                                    |el, d| el.max_w(px(180.0 * (1.0 - d))).opacity(1.0 - d),
                                                )
                                        })),
                                ),
                        )
                    })
                    // Dedicated non-interactive titlebar drag spacer to the right of the tab capsule
                    // (never wraps interactive tabs or buttons so Windows WM_NCHITTEST never turns tab clicks into window drags)
                    .child(self.window_drag_spacer(cx).min_w(px(16.0))),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .when(is_windows, |el| el.mr(px(4.0)))
                    .child({
                        let hid_new = hid.clone();
                        let sid_new = sid.clone();
                        let hid_drop = hid.clone();
                        let sid_drop = sid.clone();
                        let hid_chk = hid.clone();
                        let sid_chk = sid.clone();
                        let hid_tab_end_chk = hid.clone();
                        let sid_tab_end_chk = sid.clone();
                        let hid_tab_end_drop = hid.clone();
                        let sid_tab_end_drop = sid.clone();
                        div()
                            .id("new-tab-btn")
                            .w(px(28.0))
                            .h(px(28.0))
                            .rounded(px(999.0))
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .hover(move |s| s.bg(rgb(t.tab_hover_bg)))
                            .tooltip(hover_tooltip(
                                lang.pick("New Tab (or drop pane/tab here)", "新建标签页（也可拖入窗格或标签页）"),
                                sc_new_tab,
                                t,
                            ))
                            .drag_over::<DragTab>(move |style, drag, _, _| {
                                if drag.host_id == hid_tab_end_chk && drag.session_id == sid_tab_end_chk {
                                    style.border_l_2().border_color(rgb(t.accent))
                                } else {
                                    style
                                }
                            })
                            .on_drop(cx.listener(move |this, drag: &DragTab, _, _| {
                                if drag.host_id == hid_tab_end_drop && drag.session_id == sid_tab_end_drop {
                                    this.backend.send(HostCommand::MoveWindow {
                                        host_id: hid_tab_end_drop.clone(),
                                        session_id: sid_tab_end_drop.clone(),
                                        window_id: drag.window_id.clone(),
                                        before_window_id: None,
                                    });
                                }
                            }))
                            .drag_over::<DragPane>(move |style, drag, _, _| {
                                if drag.host_id == hid_chk && drag.session_id == sid_chk {
                                    style.bg(rgba(t.accent_soft)).border_1().border_color(rgb(t.accent))
                                } else {
                                    style
                                }
                            })
                            .on_drop(cx.listener(move |this, drag: &DragPane, _, cx| {
                                if drag.host_id == hid_drop && drag.session_id == sid_drop {
                                    this.mark_block_moved(hid_drop.clone(), drag.block_id.clone(), cx);
                                    this.pending_focus_new_window =
                                        Some((hid_drop.clone(), sid_drop.clone()));
                                    this.backend.send(HostCommand::BreakPaneToNewWindow {
                                        host_id: hid_drop.clone(),
                                        session_id: sid_drop.clone(),
                                        block_id: drag.block_id.clone(),
                                    });
                                }
                            }))
                            .on_mouse_down(
                                MouseButton::Right,
                                cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.shell_picker_open = !this.shell_picker_open;
                                    cx.notify();
                                }),
                            )
                            .on_click(cx.listener(move |this, _, _, _| {
                                let shell = this.default_shell_for_host(&hid_new);
                                this.pending_focus_new_window =
                                    Some((hid_new.clone(), sid_new.clone()));
                                this.backend.send(HostCommand::NewWindow {
                                    host_id: hid_new.clone(),
                                    session_id: sid_new.clone(),
                                    anchor_block_id: this.focused_block_id.clone(),
                                    shell,
                                });
                            }))
                            .child(icon_plus(t.text_dim, 14.5))
                    })
                    .child(
                        div()
                            .id("shell-picker-btn")
                            .w(px(20.0))
                            .h(px(28.0))
                            .rounded(px(999.0))
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .when(shell_picker_open, |el| el.bg(rgb(t.tab_hover_bg)))
                            .hover(move |s| s.bg(rgb(t.tab_hover_bg)))
                            .tooltip(hover_tooltip(
                                lang.pick("Choose Shell / WSL", "选择 Shell / WSL"),
                                None,
                                t,
                            ))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.shell_picker_open = !this.shell_picker_open;
                                cx.notify();
                            }))
                            .child(icon_arrow_down(
                                if shell_picker_open { t.text } else { t.text_dim },
                                11.5,
                            )),
                    )
                    .child({
                        let hid_flt = hid.clone();
                        let sid_flt = sid.clone();
                        div()
                            .id("new-float-btn")
                            .w(px(28.0))
                            .h(px(28.0))
                            .rounded(px(999.0))
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .hover(move |s| s.bg(rgb(t.tab_hover_bg)))
                            .tooltip(hover_tooltip(
                                lang.pick("New Floating Pane", "新建悬浮窗格"),
                                sc_new_float,
                                t,
                            ))
                            .on_click(cx.listener(move |this, _, _, _| {
                                let shell = this.default_shell_for_host(&hid_flt);
                                this.pending_focus_new_block =
                                    Some((hid_flt.clone(), sid_flt.clone()));
                                this.backend.send(HostCommand::NewFloatingPane {
                                    host_id: hid_flt.clone(),
                                    session_id: sid_flt.clone(),
                                    window_id: this.selected_window_id.clone(),
                                    anchor_block_id: this.focused_block_id.clone(),
                                    shell,
                                });
                            }))
                            .child(icon_new_float(t.text_dim))
                    }),
            )
            .when(is_windows, |el| {
                el.child(render_windows_caption_controls(is_maximized, t, lang))
            })
    }

    // ---- Level 3: Modern Floating Rounded Split Pane Cards (matching Rex.app!) ----

    fn handle_floating_mouse_move(&mut self, ev: &MouseMoveEvent, cx: &mut Context<Self>) {
        if self.split_drag.is_some() {
            if ev.pressed_button != Some(MouseButton::Left) {
                self.finish_split_drag(cx);
                return;
            }
            if let Some(ref mut drag) = self.split_drag {
                let b = drag.container_bounds;
                let ratio = if drag.is_horizontal {
                    let w = f32::from(b.size.width).max(1.0) as f64;
                    ((f32::from(ev.position.x) - f32::from(b.origin.x)) as f64 / w).clamp(0.12, 0.88)
                } else {
                    let h = f32::from(b.size.height).max(1.0) as f64;
                    ((f32::from(ev.position.y) - f32::from(b.origin.y)) as f64 / h).clamp(0.12, 0.88)
                };
                if (ratio - drag.live_ratio).abs() > 0.002 {
                    drag.live_ratio = ratio;
                    drag.dirty = true;
                    cx.notify();
                }
            }
            return;
        }
        if self.floating_drag.is_none() {
            return;
        }
        if ev.pressed_button != Some(MouseButton::Left) {
            self.finish_floating_drag(cx);
            return;
        }
        let body = self.workspace_body_bounds.get();
        let bw = f32::from(body.size.width).max(1.0) as f64;
        let bh = f32::from(body.size.height).max(1.0) as f64;
        if let Some(ref mut drag) = self.floating_drag {
            let dx = (f32::from(ev.position.x) - f32::from(drag.start_mouse.x)) as f64 / bw;
            let dy = (f32::from(ev.position.y) - f32::from(drag.start_mouse.y)) as f64 / bh;
            let [sx, sy, sw, sh] = drag.start_bounds;
            drag.live_bounds = match drag.mode {
                FloatingDragMode::Move => {
                    let nx = (sx + dx).clamp(0.0, (1.0 - sw).max(0.0));
                    let ny = (sy + dy).clamp(0.0, (1.0 - sh).max(0.0));
                    [nx, ny, sw, sh]
                }
                FloatingDragMode::ResizeE => {
                    let nw = (sw + dx).clamp(0.18, (1.0 - sx).max(0.18));
                    [sx, sy, nw, sh]
                }
                FloatingDragMode::ResizeW => {
                    let right = sx + sw;
                    let nx = (sx + dx).clamp(0.0, (right - 0.18).max(0.0));
                    let nw = (right - nx).clamp(0.18, 1.0);
                    [nx, sy, nw, sh]
                }
                FloatingDragMode::ResizeS => {
                    let nh = (sh + dy).clamp(0.16, (1.0 - sy).max(0.16));
                    [sx, sy, sw, nh]
                }
                FloatingDragMode::ResizeSE => {
                    let nw = (sw + dx).clamp(0.18, (1.0 - sx).max(0.18));
                    let nh = (sh + dy).clamp(0.16, (1.0 - sy).max(0.16));
                    [sx, sy, nw, nh]
                }
                FloatingDragMode::ResizeSW => {
                    let right = sx + sw;
                    let nx = (sx + dx).clamp(0.0, (right - 0.18).max(0.0));
                    let nw = (right - nx).clamp(0.18, 1.0);
                    let nh = (sh + dy).clamp(0.16, (1.0 - sy).max(0.16));
                    [nx, sy, nw, nh]
                }
            };
            if dx.abs() > 0.002 || dy.abs() > 0.002 {
                drag.dirty = true;
            }
            cx.notify();
        }
    }

    fn finish_split_drag(&mut self, cx: &mut Context<Self>) {
        if let Some(drag) = self.split_drag.take() {
            if drag.dirty {
                self.backend.send(HostCommand::ResizePane {
                    host_id: drag.host_id.clone(),
                    session_id: drag.session_id.clone(),
                    direction: drag.direction,
                    before_block_id: drag.before_block_id,
                    after_block_id: drag.after_block_id,
                    ratio: drag.live_ratio,
                });
                self.invalidate_window_terminal_sizes(
                    &drag.host_id,
                    &drag.session_id,
                    Some(&drag.window_id),
                    cx,
                );
            }
            cx.notify();
        }
    }

    fn finish_floating_drag(&mut self, cx: &mut Context<Self>) {
        self.finish_split_drag(cx);
        if let Some(drag) = self.floating_drag.take() {
            if drag.dirty {
                self.backend.send(HostCommand::ResizeLayer {
                    host_id: drag.host_id.clone(),
                    session_id: drag.session_id.clone(),
                    layer_id: drag.layer_id,
                    bounds: drag.live_bounds,
                });
                self.invalidate_window_terminal_sizes(
                    &drag.host_id,
                    &drag.session_id,
                    Some(&drag.window_id),
                    cx,
                );
            }
            cx.notify();
        }
    }

    fn render_pane_tree(
        &mut self,
        host: &HostSnapshot,
        session_id: &str,
        win: &WindowView,
        node: &LayoutNode,
        floating_ctx: Option<(&str, [f64; 4])>,
        pane_count: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if let Some(split) = &node.split {
            let t = self.theme;
            let is_horizontal = split.direction == "horizontal";
            let before_bid = first_leaf_block_id(&split.before);
            let after_bid = first_leaf_block_id(&split.after);
            let split_key = node.split_id.clone().unwrap_or_else(|| {
                format!(
                    "{}:{}:{}",
                    split.direction,
                    before_bid.as_deref().unwrap_or(""),
                    after_bid.as_deref().unwrap_or("")
                )
            });
            let is_dragging_this = self
                .split_drag
                .as_ref()
                .is_some_and(|d| d.split_key == split_key && d.host_id == host.config.id && d.session_id == session_id);
            let live_ratio = self
                .split_drag
                .as_ref()
                .filter(|d| d.split_key == split_key && d.host_id == host.config.id && d.session_id == session_id)
                .map(|d| d.live_ratio)
                .unwrap_or(split.ratio)
                .clamp(0.12, 0.88);
            let ratio = live_ratio as f32;

            let before_el = self.render_pane_tree(host, session_id, win, &split.before, floating_ctx, pane_count, cx);
            let after_el = self.render_pane_tree(host, session_id, win, &split.after, floating_ctx, pane_count, cx);

            let bounds_cell = Rc::new(Cell::new(Bounds::default()));
            let bounds_for_canvas = bounds_cell.clone();
            let hid_s = host.config.id.clone();
            let sid_s = session_id.to_string();
            let wid_s = win.window_id.clone();
            let dir_s = split.direction.clone();
            let split_key_s = split_key.clone();
            let handle_grp = SharedString::from(format!("split-grp-{split_key}"));

            let divider: AnyElement = if let (Some(b_bid), Some(a_bid)) = (before_bid, after_bid) {
                let handle = div()
                    .id(SharedString::from(format!("split-handle-{split_key}")))
                    .group(handle_grp.clone())
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            if ev.click_count >= 2 {
                                // Double-click divider resets split evenly to 50/50
                                this.backend.send(HostCommand::ResizePane {
                                    host_id: hid_s.clone(),
                                    session_id: sid_s.clone(),
                                    direction: dir_s.clone(),
                                    before_block_id: b_bid.clone(),
                                    after_block_id: a_bid.clone(),
                                    ratio: 0.5,
                                });
                                this.invalidate_window_terminal_sizes(&hid_s, &sid_s, Some(&wid_s), cx);
                                cx.notify();
                                return;
                            }
                            let cb = bounds_cell.get();
                            this.split_drag = Some(SplitDragState {
                                host_id: hid_s.clone(),
                                session_id: sid_s.clone(),
                                window_id: wid_s.clone(),
                                split_key: split_key_s.clone(),
                                direction: dir_s.clone(),
                                before_block_id: b_bid.clone(),
                                after_block_id: a_bid.clone(),
                                is_horizontal,
                                container_bounds: cb,
                                live_ratio,
                                dirty: false,
                            });
                            cx.notify();
                        }),
                    );
                if is_horizontal {
                    handle
                        .w(px(8.0))
                        .h_full()
                        .cursor_col_resize()
                        .child(
                            div()
                                .w(px(3.0))
                                .h(px(36.0))
                                .rounded(px(99.0))
                                .bg(rgb(if is_dragging_this { t.accent } else { t.border }))
                                .opacity(if is_dragging_this { 1.0 } else { 0.0 })
                                .group_hover(handle_grp, move |s| s.opacity(0.95).bg(rgb(t.accent))),
                        )
                        .into_any_element()
                } else {
                    handle
                        .h(px(8.0))
                        .w_full()
                        .cursor_row_resize()
                        .child(
                            div()
                                .h(px(3.0))
                                .w(px(36.0))
                                .rounded(px(99.0))
                                .bg(rgb(if is_dragging_this { t.accent } else { t.border }))
                                .opacity(if is_dragging_this { 1.0 } else { 0.0 })
                                .group_hover(handle_grp, move |s| s.opacity(0.95).bg(rgb(t.accent))),
                        )
                        .into_any_element()
                }
            } else if is_horizontal {
                div().w(px(8.0)).h_full().flex_shrink_0().into_any_element()
            } else {
                div().h(px(8.0)).w_full().flex_shrink_0().into_any_element()
            };

            let container = if is_horizontal {
                div().relative().size_full().flex().flex_row()
            } else {
                div().relative().size_full().flex().flex_col()
            };
            return container
                .child(
                    canvas(
                        move |bounds, _, _| {
                            bounds_for_canvas.set(bounds);
                        },
                        |_, _, _, _| {},
                    )
                    .absolute()
                    .inset_0()
                    .size_full(),
                )
                .child(
                    div()
                        .flex_basis(px(0.0))
                        .flex_grow(ratio)
                        .min_w(px(0.0))
                        .min_h(px(0.0))
                        .size_full()
                        .child(before_el),
                )
                .child(divider)
                .child(
                    div()
                        .flex_basis(px(0.0))
                        .flex_grow(1.0 - ratio)
                        .min_w(px(0.0))
                        .min_h(px(0.0))
                        .size_full()
                        .child(after_el),
                )
                .into_any_element();
        }

        if let Some(bid) = &node.block_id {
            return self
                .render_single_pane(host, session_id, win, bid, floating_ctx, pane_count, cx)
                .into_any_element();
        }
        div().size_full().into_any_element()
    }

    fn render_single_pane(
        &mut self,
        host: &HostSnapshot,
        session_id: &str,
        win: &WindowView,
        block_id: &str,
        floating_ctx: Option<(&str, [f64; 4])>,
        pane_count: usize,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let t = self.theme;
        let hid = host.config.id.clone();
        let sid = session_id.to_string();
        let wid = win.window_id.clone();
        let bid = block_id.to_string();
        let is_focused = self.focused_block_id.as_deref() == Some(block_id);
        let is_zoomed = win.zoomed_block_id.as_deref() == Some(block_id);
        let is_floating = floating_ctx.is_some();
        let floating_layer_id = floating_ctx.map(|(lid, _)| lid.to_string());
        let floating_bounds = floating_ctx.map(|(_, b)| b);
        let anchor_tiled_bid = win.first_tiled_block_id().map(String::from);

        let meta = host.blocks.get(block_id);
        let raw_block_label = win
            .blocks()
            .into_iter()
            .find(|b| b.block_id == block_id)
            .and_then(|b| b.label.clone());
        let block_custom_label = custom_block_label(raw_block_label.as_deref())
            .unwrap_or("")
            .to_string();
        let prog = program_name(meta);
        let title = block_title_with_label(raw_block_label.as_deref(), meta);
        let (pane_primary, subtitle_path) = split_block_title_parts(raw_block_label.as_deref(), meta);

        let peer_owner = host.block_peer_owner_label(&sid, &bid);
        let terminal_entity = self.get_or_create_terminal(&hid, &sid, &bid, cx);
        if terminal_entity.read(cx).peer_owner != peer_owner {
            terminal_entity.update(cx, |tv, _| {
                tv.peer_owner = peer_owner;
            });
        }
        let drag_pane = DragPane {
            host_id: hid.clone(),
            session_id: sid.clone(),
            source_window_id: wid.clone(),
            block_id: bid.clone(),
            title: title.clone(),
            program: prog.clone(),
        };

        let hid_split_h = hid.clone();
        let sid_split_h = sid.clone();
        let bid_split_h = bid.clone();
        let hid_split_v = hid.clone();
        let sid_split_v = sid.clone();
        let bid_split_v = bid.clone();
        let hid_zoom = hid.clone();
        let sid_zoom = sid.clone();
        let bid_zoom = bid.clone();
        let hid_flt_btn = hid.clone();
        let sid_flt_btn = sid.clone();
        let wid_flt_btn = wid.clone();
        let bid_flt_btn = bid.clone();
        let hid_close = hid.clone();
        let sid_close = sid.clone();
        let bid_close = bid.clone();

        let hid_focus = hid.clone();
        let sid_focus = sid.clone();
        let wid_focus = wid.clone();
        let bid_focus = bid.clone();
        let lid_focus = floating_layer_id.clone();

        let hid_drag_move = hid.clone();
        let sid_drag_move = sid.clone();
        let wid_drag_move = wid.clone();
        let bid_drag_move = bid.clone();
        let lid_drag_move = floating_layer_id.clone();

        let hid_drag_res = hid.clone();
        let sid_drag_res = sid.clone();
        let wid_drag_res = wid.clone();
        let bid_drag_res = bid.clone();
        let lid_drag_res = floating_layer_id.clone();

        let hid_pane_ctx = hid.clone();
        let sid_pane_ctx = sid.clone();
        let wid_pane_ctx = wid.clone();
        let bid_pane_ctx = bid.clone();
        let anchor_tiled_ctx = anchor_tiled_bid.clone();
        let pane_drag_sub = self
            .lang()
            .pick("Drop onto a tab, +, or another pane", "拖到标签页、+ 或其他窗格");

        let hid_drop_mv = hid.clone();
        let sid_drop_mv = sid.clone();
        let bid_drop_mv = bid.clone();
        let hid_drop = hid.clone();
        let sid_drop = sid.clone();
        let wid_drop = wid.clone();
        let bid_drop = bid.clone();
        let drop_preview_zone = if cx.has_active_drag() {
            self.pane_drop_preview
                .as_ref()
                .filter(|(target_bid, _)| target_bid == &bid)
                .map(|(_, z)| *z)
        } else {
            None
        };
        let hid_file_drop = hid.clone();
        let sid_file_drop = sid.clone();
        let wid_file_drop = wid.clone();
        let bid_file_drop = bid.clone();
        let term_for_file_drop = terminal_entity.clone();

        let lang = self.lang();
        let sc_split_h = self.shortcut_hint(AppAction::SplitRight);
        let sc_split_v = self.shortcut_hint(AppAction::SplitDown);
        let sc_float = self.shortcut_hint(AppAction::ToggleFloatPane);
        let sc_zoom = self.shortcut_hint(AppAction::ZoomPane);
        let sc_close_pane = self.shortcut_hint(AppAction::ClosePane);
        let pane_group = SharedString::from(format!("pane-grp-{hid}-{bid}"));
        let bkey = (hid.clone(), bid.clone());
        let is_entering_pane = self.entering_blocks.contains(&bkey);
        let is_closing_pane = self.closing_blocks.contains(&bkey);
        let moved_seq = self.moved_blocks.get(&bkey).copied();
        let can_zoom = pane_count > 1 || is_zoomed;
        let can_float = pane_count > 1 || is_floating;

        let pane_git_repo: Option<(crate::git::GitRepoWorktrees, String)> = meta
            .and_then(|m| m.pwd.as_deref())
            .and_then(|p| host.worktree_for_cwd(p))
            .map(|(repo, wt)| (repo.clone(), crate::git::normalize_path_key(&wt.path)));
        let pane_state = meta.and_then(|m| m.top_status()).map(|st| st.state.as_str());
        let pane_is_working = pane_state == Some("working");
        let pane_has_unseen = meta.is_some_and(|m| m.unseen && !is_focused);
        let pane_icon_badge = resolve_icon_status_kind(pane_state, pane_has_unseen);
        let use_cutout = self.config.pane_icon_cutout;
        let working_effect = self.config.working_icon_effect;
        let working_comet_rgb = program_accent_color(&prog, t.dark, t.working);
        let working_comet_id = SharedString::from(format!(
            "pane-glow-{hid}-{bid}-{:?}",
            working_effect
        ));

        // Each split pane is an opaque, subtly lifted Rex-style card — either with the signature
        // top-left icon cutout contour or a classic rounded rectangle depending on user preference.
        let pane_border: Hsla = if drop_preview_zone.is_some() {
            rgb(t.accent).into()
        } else if is_floating {
            if is_focused {
                rgb(t.accent).into()
            } else {
                rgb(t.border).into()
            }
        } else if t.dark {
            rgba(0xFFFFFF18).into()
        } else {
            rgba(0x00000014).into()
        };
        let pane_fill_rgb = t.pane_bg;
        let pane_dark = t.dark;
        let classic_shadows: Vec<BoxShadow> = if is_floating {
            vec![
                BoxShadow {
                    color: rgba(if t.dark { 0x00000066 } else { 0x00000022 }).into(),
                    offset: point(px(0.0), px(8.0)),
                    blur_radius: px(20.0),
                    spread_radius: px(-2.0),
                    inset: false,
                },
                BoxShadow {
                    color: rgba(if t.dark { 0x00000048 } else { 0x00000014 }).into(),
                    offset: point(px(0.0), px(1.5)),
                    blur_radius: px(4.0),
                    spread_radius: px(0.0),
                    inset: false,
                },
            ]
        } else if cfg!(target_os = "macos") {
            if t.dark {
                vec![
                    BoxShadow {
                        color: rgba(0x00000020).into(),
                        offset: point(px(0.0), px(1.5)),
                        blur_radius: px(4.5),
                        spread_radius: px(-1.0),
                        inset: false,
                    },
                    BoxShadow {
                        color: rgba(0x00000022).into(),
                        offset: point(px(0.0), px(0.5)),
                        blur_radius: px(1.5),
                        spread_radius: px(0.0),
                        inset: false,
                    },
                ]
            } else {
                vec![
                    BoxShadow {
                        color: rgba(0x0000000C).into(),
                        offset: point(px(0.0), px(1.5)),
                        blur_radius: px(5.0),
                        spread_radius: px(-1.0),
                        inset: false,
                    },
                    BoxShadow {
                        color: rgba(0x0000000A).into(),
                        offset: point(px(0.0), px(0.5)),
                        blur_radius: px(1.5),
                        spread_radius: px(0.0),
                        inset: false,
                    },
                ]
            }
        } else if t.dark {
            vec![
                BoxShadow {
                    color: rgba(0x0000001C).into(),
                    offset: point(px(0.0), px(1.0)),
                    blur_radius: px(3.0),
                    spread_radius: px(-1.0),
                    inset: false,
                },
                BoxShadow {
                    color: rgba(0x0000001E).into(),
                    offset: point(px(0.0), px(0.5)),
                    blur_radius: px(1.0),
                    spread_radius: px(0.0),
                    inset: false,
                },
            ]
        } else {
            vec![
                BoxShadow {
                    color: rgba(0x0000000A).into(),
                    offset: point(px(0.0), px(1.0)),
                    blur_radius: px(3.0),
                    spread_radius: px(-1.0),
                    inset: false,
                },
                BoxShadow {
                    color: rgba(0x00000008).into(),
                    offset: point(px(0.0), px(0.5)),
                    blur_radius: px(1.0),
                    spread_radius: px(0.0),
                    inset: false,
                },
            ]
        };
        let cutout_working_el = if use_cutout && pane_is_working {
            render_working_icon_effect(
                working_effect,
                working_comet_id.clone(),
                working_comet_rgb,
                pane_dark,
                PANE_CORNER_ICON_INSET - 3.0,
                PANE_CORNER_ICON_INSET - 3.0,
                PANE_CORNER_ICON_SIZE + 6.0,
                self.last_window_active,
            )
        } else {
            None
        };
        let inline_working_el = if !use_cutout && pane_is_working {
            render_working_icon_effect(
                working_effect,
                working_comet_id,
                working_comet_rgb,
                pane_dark,
                -3.0,
                -3.0,
                26.0,
                self.last_window_active,
            )
        } else {
            None
        };
        let card = div()
            .id(SharedString::from(format!("pane-{hid}-{bid}")))
            .group(pane_group.clone())
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .when(use_cutout, |el| {
                el.child(
                    canvas(
                        |_, _, _| {},
                        move |rect, _, window, _| {
                            paint_notched_pane_surface(
                                rect,
                                pane_fill_rgb,
                                pane_border,
                                pane_dark,
                                is_floating,
                                window,
                            );
                        },
                    )
                    .absolute()
                    .inset_0()
                    .size_full(),
                )
                .when_some(cutout_working_el, |el, glow| el.child(glow))
                .child(
                    div()
                        .absolute()
                        .left(px(PANE_CORNER_ICON_INSET))
                        .top(px(PANE_CORNER_ICON_INSET))
                        .child(pane_corner_badge(
                            &prog,
                            PANE_CORNER_ICON_SIZE,
                            &t,
                            pane_icon_badge,
                        )),
                )
            })
            .when(!use_cutout, |el| {
                el.rounded(px(PANE_CORNER_RADIUS))
                    .bg(rgb(t.pane_bg))
                    .border_1()
                    .border_color(pane_border)
                    .shadow(classic_shadows)
                    .overflow_hidden()
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    if let Some(ref lid) = lid_focus {
                        this.backend.send(HostCommand::RaiseLayer {
                            host_id: hid_focus.clone(),
                            session_id: sid_focus.clone(),
                            layer_id: lid.clone(),
                        });
                    }
                    this.focus_pane(
                        hid_focus.clone(),
                        sid_focus.clone(),
                        wid_focus.clone(),
                        bid_focus.clone(),
                        cx,
                    );
                }),
            )
            .on_drag_move::<DragPane>(cx.listener(move |this, ev: &DragMoveEvent<DragPane>, _, cx| {
                let drag = ev.drag(cx);
                let valid = drag.host_id == hid_drop_mv
                    && drag.session_id == sid_drop_mv
                    && drag.block_id != bid_drop_mv;
                if !valid {
                    return;
                }
                if ev.bounds.contains(&ev.event.position) {
                    let zone = compute_pane_drop_zone(ev.event.position, ev.bounds);
                    let next = Some((bid_drop_mv.clone(), zone));
                    if this.pane_drop_preview != next {
                        this.pane_drop_preview = next;
                        cx.notify();
                    }
                } else if this
                    .pane_drop_preview
                    .as_ref()
                    .is_some_and(|(b, _)| b == &bid_drop_mv)
                {
                    this.pane_drop_preview = None;
                    cx.notify();
                }
            }))
            .drag_over::<gpui::ExternalPaths>(move |style, _, _, _| {
                style
                    .rounded(px(PANE_CORNER_RADIUS))
                    .border_2()
                    .border_color(rgb(t.accent))
            })
            .on_drop(cx.listener(move |this, paths: &gpui::ExternalPaths, window, cx| {
                if paths.0.is_empty() {
                    return;
                }
                this.focus_pane(
                    hid_file_drop.clone(),
                    sid_file_drop.clone(),
                    wid_file_drop.clone(),
                    bid_file_drop.clone(),
                    cx,
                );
                let files = paths.0.to_vec();
                term_for_file_drop.update(cx, |tv, cx| {
                    window.focus(&tv.focus_handle, cx);
                    tv.attach_external_paths(files, cx);
                });
            }))
            .on_drop(cx.listener(move |this, drag: &DragPane, _, cx| {
                let preview = this.pane_drop_preview.take();
                if drag.host_id != hid_drop || drag.session_id != sid_drop || drag.block_id == bid_drop {
                    cx.notify();
                    return;
                }
                let zone = preview
                    .filter(|(b, _)| b == &bid_drop)
                    .map(|(_, z)| z)
                    .unwrap_or(PaneDropZone::Center);
                this.mark_block_moved(hid_drop.clone(), drag.block_id.clone(), cx);
                match zone {
                    PaneDropZone::Left => {
                        this.backend.send(HostCommand::MoveBlock {
                            host_id: hid_drop.clone(),
                            session_id: sid_drop.clone(),
                            block_id: drag.block_id.clone(),
                            anchor_block_id: bid_drop.clone(),
                            direction: "horizontal".into(),
                            side: "before".into(),
                        });
                    }
                    PaneDropZone::Right => {
                        this.backend.send(HostCommand::MoveBlock {
                            host_id: hid_drop.clone(),
                            session_id: sid_drop.clone(),
                            block_id: drag.block_id.clone(),
                            anchor_block_id: bid_drop.clone(),
                            direction: "horizontal".into(),
                            side: "after".into(),
                        });
                    }
                    PaneDropZone::Top => {
                        this.backend.send(HostCommand::MoveBlock {
                            host_id: hid_drop.clone(),
                            session_id: sid_drop.clone(),
                            block_id: drag.block_id.clone(),
                            anchor_block_id: bid_drop.clone(),
                            direction: "vertical".into(),
                            side: "before".into(),
                        });
                    }
                    PaneDropZone::Bottom => {
                        this.backend.send(HostCommand::MoveBlock {
                            host_id: hid_drop.clone(),
                            session_id: sid_drop.clone(),
                            block_id: drag.block_id.clone(),
                            anchor_block_id: bid_drop.clone(),
                            direction: "vertical".into(),
                            side: "after".into(),
                        });
                    }
                    PaneDropZone::Center => {
                        if drag.source_window_id == wid_drop {
                            this.mark_block_moved(hid_drop.clone(), bid_drop.clone(), cx);
                            this.backend.send(HostCommand::SwapBlocks {
                                host_id: hid_drop.clone(),
                                session_id: sid_drop.clone(),
                                block_id: drag.block_id.clone(),
                                other_block_id: bid_drop.clone(),
                            });
                        } else {
                            this.backend.send(HostCommand::MoveBlock {
                                host_id: hid_drop.clone(),
                                session_id: sid_drop.clone(),
                                block_id: drag.block_id.clone(),
                                anchor_block_id: bid_drop.clone(),
                                direction: "horizontal".into(),
                                side: "after".into(),
                            });
                        }
                    }
                }
                this.focus_pane(hid_drop.clone(), sid_drop.clone(), wid_drop.clone(), drag.block_id.clone(), cx);
            }))
            // Pane titlebar: notched mode aligns midline to the floating 22×22 corner icon;
            // classic mode renders the 20×20 icon (with badge & working glow) inline inside the header.
            .child(
                div()
                    .id(SharedString::from(format!("pane-hdr-{bid}")))
                    .h(px(if use_cutout { PANE_HEADER_HEIGHT } else { 34.0 }))
                    .when(use_cutout, |el| {
                        el.mb(px((PANE_NOTCH_SIZE - PANE_HEADER_HEIGHT).max(0.0)))
                    })
                    .w_full()
                    .pl(px(if use_cutout { PANE_NOTCH_SIZE + 10.0 } else { 11.0 }))
                    .pr(px(10.0))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .cursor_grab()
                    .when(!is_floating, |el| {
                        el.on_drag(drag_pane, move |drag, _, _, cx| {
                            cx.new(|_| DragGhostView {
                                title: drag.title.clone().into(),
                                subtitle: pane_drag_sub.into(),
                                program: Some(drag.program.clone()),
                                theme: t,
                            })
                        })
                    })
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            this.open_context_menu(
                                ev.position,
                                ContextMenuKind::Pane {
                                    host_id: hid_pane_ctx.clone(),
                                    session_id: sid_pane_ctx.clone(),
                                    window_id: wid_pane_ctx.clone(),
                                    block_id: bid_pane_ctx.clone(),
                                    current_label: block_custom_label.clone(),
                                    is_floating,
                                    can_float,
                                    anchor_tiled_block_id: anchor_tiled_ctx.clone(),
                                },
                                cx,
                            );
                        }),
                    )
                    .when(is_floating, |el| {
                        let start_b = floating_bounds.unwrap_or([0.15, 0.12, 0.68, 0.72]);
                        el.on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                                cx.stop_propagation();
                                if let Some(ref lid) = lid_drag_move {
                                    this.backend.send(HostCommand::RaiseLayer {
                                        host_id: hid_drag_move.clone(),
                                        session_id: sid_drag_move.clone(),
                                        layer_id: lid.clone(),
                                    });
                                    this.floating_drag = Some(FloatingDragState {
                                        host_id: hid_drag_move.clone(),
                                        session_id: sid_drag_move.clone(),
                                        window_id: wid_drag_move.clone(),
                                        layer_id: lid.clone(),
                                        mode: FloatingDragMode::Move,
                                        start_mouse: ev.position,
                                        start_bounds: start_b,
                                        live_bounds: start_b,
                                        dirty: false,
                                    });
                                }
                                this.focus_pane(
                                    hid_drag_move.clone(),
                                    sid_drag_move.clone(),
                                    wid_drag_move.clone(),
                                    bid_drag_move.clone(),
                                    cx,
                                );
                            }),
                        )
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .flex()
                            .items_center()
                            .gap(px(7.5))
                            .when(!use_cutout, |el| {
                                el.child(
                                    div()
                                        .relative()
                                        .w(px(20.0))
                                        .h(px(20.0))
                                        .flex_shrink_0()
                                        .when_some(inline_working_el, |wrap, glow| wrap.child(glow))
                                        .child(pane_corner_badge(&prog, 20.0, &t, pane_icon_badge)),
                                )
                            })
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .overflow_hidden()
                                    .flex()
                                    .items_center()
                                    .gap(px(5.5))
                                    .child(
                                        div()
                                            .when(subtitle_path.is_some(), |el| el.flex_shrink_0())
                                            .when(subtitle_path.is_none(), |el| el.min_w(px(0.0)).truncate())
                                            .text_size(px(12.5))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(if is_focused { t.text } else { t.text_dim }))
                                            .child(pane_primary),
                                    )
                                    .when_some(subtitle_path, |el, p| {
                                        let copy_path = meta
                                            .and_then(|m| m.pwd.as_deref())
                                            .and_then(crate::state::host::normalize_pwd_path)
                                            .unwrap_or_else(|| p.clone());
                                        let is_copied = self
                                            .copied_pane_path
                                            .as_ref()
                                            .is_some_and(|(h, b)| h == &hid && b == &bid);
                                        let hid_cp = hid.clone();
                                        let bid_cp = bid.clone();
                                        let copy_path_click = copy_path.clone();
                                        let label = if is_copied {
                                            format!("{p} ✓")
                                        } else {
                                            p
                                        };
                                        el.child(
                                            div()
                                                .flex_1()
                                                .min_w(px(0.0))
                                                .flex()
                                                .items_center()
                                                .child(
                                                    div()
                                                        .id(SharedString::from(format!("pane-path-{bid}")))
                                                        .min_w(px(0.0))
                                                        .px(px(3.5))
                                                        .py(px(0.5))
                                                        .rounded(px(4.0))
                                                        .overflow_hidden()
                                                        .text_size(px(12.5))
                                                        .font_weight(FontWeight::NORMAL)
                                                        .text_color(rgb(if is_copied { t.accent } else { t.text_dim }))
                                                        .opacity(if is_copied { 1.0 } else { 0.78 })
                                                        .truncate()
                                                        .cursor_pointer()
                                                        .hover(move |s| {
                                                            s.bg(rgb(t.sidebar_hover))
                                                                .text_color(rgb(t.text))
                                                                .opacity(1.0)
                                                        })
                                                        .tooltip(hover_tooltip(
                                                            if is_copied {
                                                                lang.pick("Copied path", "已复制路径")
                                                            } else {
                                                                lang.pick("Click to copy path", "点击复制路径")
                                                            },
                                                            Some(copy_path),
                                                            t,
                                                        ))
                                                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                                            cx.stop_propagation();
                                                        })
                                                        .on_click(cx.listener(move |this, _, _, cx| {
                                                            this.copy_pane_path(
                                                                &hid_cp,
                                                                &bid_cp,
                                                                copy_path_click.clone(),
                                                                cx,
                                                            );
                                                        }))
                                                        .child(label),
                                                ),
                                        )
                                    }),
                            ),
                    )
                    // Right-aligned lightweight current worktree badge (branch + count); hover expands full list
                    .when_some(pane_git_repo, |el, (repo, active_wt_norm)| {
                        let Some(active_wt) = repo
                            .worktrees
                            .iter()
                            .find(|wt| crate::git::normalize_path_key(&wt.path) == active_wt_norm)
                            .or_else(|| repo.worktrees.first())
                        else {
                            return el;
                        };
                        let wt_count = repo.worktrees.len();
                        let tab_count = host
                            .session_tabs_in_worktree(session_id, &active_wt.path)
                            .len();
                        let is_hover_open = self
                            .hovered_pane_wt_menu
                            .as_ref()
                            .is_some_and(|st| st.host_id == host.config.id && st.block_id == bid);
                        let badge_fg = if is_hover_open { t.accent } else { t.text_dim };
                        let badge_bg: Hsla = if is_hover_open {
                            rgba((t.accent << 8) | if t.dark { 0x26 } else { 0x1A }).into()
                        } else if t.dark {
                            rgba(0xFFFFFF0C).into()
                        } else {
                            rgba(0x00000008).into()
                        };

                        let strip_bounds_cell = Rc::new(Cell::new(Bounds::default()));
                        let strip_bounds_canvas = strip_bounds_cell.clone();
                        let strip_bounds_hover = strip_bounds_cell;
                        let hid_h = host.config.id.clone();
                        let sid_h = session_id.to_string();
                        let bid_h = bid.clone();
                        let root_h = repo.repo_root.clone();
                        let active_h = active_wt_norm;

                        let hid_ctx = host.config.id.clone();
                        let sid_ctx = session_id.to_string();
                        let root_ctx = repo.repo_root.clone();
                        let name_ctx = repo.repo_name.clone();
                        let path_ctx = active_wt.path.clone();
                        let dir_ctx = active_wt.dir_name.clone();
                        let branch_ctx = active_wt.branch.clone();
                        let is_main = active_wt.is_main;

                        el.child(
                            div()
                                .id(SharedString::from(format!("pane-git-strip-{bid}")))
                                .relative()
                                .flex_shrink_0()
                                .max_w(px(164.0))
                                .px(px(6.0))
                                .py(px(1.5))
                                .rounded(px(5.0))
                                .bg(badge_bg)
                                .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                .cursor_pointer()
                                .flex()
                                .items_center()
                                .gap(px(4.0))
                                .text_size(px(10.5))
                                .text_color(rgb(badge_fg))
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .on_mouse_down(
                                    MouseButton::Right,
                                    cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                                        cx.stop_propagation();
                                        this.open_context_menu(
                                            ev.position,
                                            ContextMenuKind::Worktree {
                                                host_id: hid_ctx.clone(),
                                                session_id: sid_ctx.clone(),
                                                repo_root: root_ctx.clone(),
                                                repo_name: name_ctx.clone(),
                                                worktree_path: path_ctx.clone(),
                                                dir_name: dir_ctx.clone(),
                                                branch: branch_ctx.clone(),
                                                is_main,
                                                tab_count,
                                            },
                                            cx,
                                        );
                                    }),
                                )
                                .on_hover(cx.listener(move |this, hovered: &bool, window, cx| {
                                    let b = strip_bounds_hover.get();
                                    let anchor = if f32::from(b.size.width) > 0.0 {
                                        point(b.right(), b.bottom())
                                    } else {
                                        let mp = window.mouse_position();
                                        point(mp.x, mp.y + px(12.0))
                                    };
                                    this.hover_pane_wt_trigger(
                                        hid_h.clone(),
                                        sid_h.clone(),
                                        bid_h.clone(),
                                        root_h.clone(),
                                        active_h.clone(),
                                        anchor,
                                        *hovered,
                                        cx,
                                    );
                                }))
                                .child(
                                    canvas(
                                        move |bounds, _, _| {
                                            strip_bounds_canvas.set(bounds);
                                        },
                                        |_, _, _, _| {},
                                    )
                                    .absolute()
                                    .inset_0()
                                    .size_full(),
                                )
                                .child(icon_git_branch(badge_fg, 10.5))
                                .child(
                                    div()
                                        .min_w(px(0.0))
                                        .truncate()
                                        .font_weight(FontWeight::MEDIUM)
                                        .child(active_wt.branch.clone()),
                                )
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .px(px(3.5))
                                        .rounded(px(3.5))
                                        .bg(rgba(if t.dark { 0xFFFFFF14 } else { 0x00000010 }))
                                        .text_size(px(9.5))
                                        .text_color(rgb(badge_fg))
                                        .child(format!("{wt_count}")),
                                ),
                        )
                    })
                    // Rex macOS top-right crisp geometric buttons: hidden when unfocused & not hovered
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(3.0))
                            .when(!is_focused, |el| {
                                el.opacity(0.0).group_hover(pane_group, |s| s.opacity(1.0))
                            })
                            .child(pane_icon_btn(
                                format!("split-h-{bid}"),
                                icon_split_right(t.text_dim),
                                lang.pick("Split Pane Right", "向右分屏"),
                                sc_split_h,
                                t,
                                true,
                                cx.listener(move |this, _, _, _| {
                                    let shell = this.default_shell_for_host(&hid_split_h);
                                    this.pending_focus_new_block =
                                        Some((hid_split_h.clone(), sid_split_h.clone()));
                                    this.backend.send(HostCommand::SplitBlock {
                                        host_id: hid_split_h.clone(),
                                        session_id: sid_split_h.clone(),
                                        anchor_block_id: bid_split_h.clone(),
                                        direction: "horizontal".into(),
                                        shell,
                                    });
                                }),
                            ))
                            .child(pane_icon_btn(
                                format!("split-v-{bid}"),
                                icon_split_down(t.text_dim),
                                lang.pick("Split Pane Down", "向下分屏"),
                                sc_split_v,
                                t,
                                true,
                                cx.listener(move |this, _, _, _| {
                                    let shell = this.default_shell_for_host(&hid_split_v);
                                    this.pending_focus_new_block =
                                        Some((hid_split_v.clone(), sid_split_v.clone()));
                                    this.backend.send(HostCommand::SplitBlock {
                                        host_id: hid_split_v.clone(),
                                        session_id: sid_split_v.clone(),
                                        anchor_block_id: bid_split_v.clone(),
                                        direction: "vertical".into(),
                                        shell,
                                    });
                                }),
                            ))
                            .child(pane_icon_btn(
                                format!("float-{bid}"),
                                icon_float(
                                    is_floating,
                                    if !can_float {
                                        t.text_faint
                                    } else if is_floating {
                                        t.accent
                                    } else {
                                        t.text_dim
                                    },
                                ),
                                if !can_float {
                                    lang.pick("Float (split into multiple panes first)", "悬浮（需先分屏）")
                                } else if is_floating {
                                    lang.pick("Dock to Tiled Layout", "停靠到平铺布局")
                                } else {
                                    lang.pick("Float Pane", "悬浮窗格")
                                },
                                if can_float { sc_float } else { None },
                                t,
                                can_float,
                                cx.listener(move |this, _, _, cx| {
                                    if is_floating {
                                        this.backend.send(HostCommand::UnfloatBlock {
                                            host_id: hid_flt_btn.clone(),
                                            session_id: sid_flt_btn.clone(),
                                            block_id: bid_flt_btn.clone(),
                                            anchor_tiled_block_id: anchor_tiled_bid.clone(),
                                        });
                                    } else {
                                        this.backend.send(HostCommand::FloatBlock {
                                            host_id: hid_flt_btn.clone(),
                                            session_id: sid_flt_btn.clone(),
                                            window_id: Some(wid_flt_btn.clone()),
                                            block_id: bid_flt_btn.clone(),
                                        });
                                    }
                                    cx.notify();
                                }),
                            ))
                            .child(pane_icon_btn(
                                format!("zoom-{bid}"),
                                icon_zoom(is_zoomed, if can_zoom { t.text_dim } else { t.text_faint }),
                                if !can_zoom {
                                    lang.pick("Zoom (split into multiple panes first)", "最大化（需先分屏）")
                                } else if is_zoomed {
                                    lang.pick("Restore Pane", "还原窗格")
                                } else {
                                    lang.pick("Zoom Pane", "最大化窗格")
                                },
                                if can_zoom { sc_zoom } else { None },
                                t,
                                can_zoom,
                                cx.listener(move |this, _, _, cx| {
                                    this.zoom_anim_gen = this.zoom_anim_gen.wrapping_add(1);
                                    this.backend.send(HostCommand::ZoomBlock {
                                        host_id: hid_zoom.clone(),
                                        session_id: sid_zoom.clone(),
                                        block_id: bid_zoom.clone(),
                                    });
                                    cx.notify();
                                }),
                            ))
                            .child(pane_icon_btn(
                                format!("close-{bid}"),
                                icon_close(t.text_dim, 13.5),
                                lang.pick("Close Pane", "关闭窗格"),
                                sc_close_pane,
                                t,
                                true,
                                cx.listener(move |this, _, _, cx| {
                                    this.close_block_animated(
                                        hid_close.clone(),
                                        sid_close.clone(),
                                        bid_close.clone(),
                                        cx,
                                    );
                                }),
                            )),
                    ),
            )
            // Live libghostty-vt GPU terminal canvas (clipped to bottom rounded corners of notched card)
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h(px(0.0))
                    .w_full()
                    .pb(px(if cfg!(target_os = "macos") { 3.0 } else { 2.0 }))
                    .rounded_b(px(PANE_CORNER_RADIUS))
                    .overflow_hidden()
                    .child(terminal_entity)
                    .when_some(
                        self.terminal_search
                            .as_ref()
                            .filter(|s| s.host_id == host.config.id && s.block_id == bid)
                            .map(|s| (s.input.clone(), s.query.clone())),
                        |el, (search_input, search_query)| {
                            let (match_total, match_sel) = self
                                .backend
                                .terminal_state(&host.config.id, &bid)
                                .map(|st| {
                                    let f = st.snapshot_frame();
                                    (f.search_total, f.search_selected)
                                })
                                .unwrap_or((0, None));
                            let has_query = !search_query.is_empty();
                            let count_label = if !has_query {
                                String::new()
                            } else if match_total == 0 {
                                "0/0".to_string()
                            } else {
                                let cur = match_sel.map(|i| i + 1).unwrap_or(1);
                                format!("{cur}/{match_total}")
                            };
                            let count_color = if has_query && match_total == 0 {
                                t.error
                            } else {
                                t.text_dim
                            };
                            let bar_bg = if t.dark {
                                rgba((t.sidebar_bg << 8) | 0xF2)
                            } else {
                                rgba((t.pane_bg << 8) | 0xF5)
                            };
                            el.child(
                                div()
                                    .id(SharedString::from(format!("term-search-bar-{bid}")))
                                    .absolute()
                                    .top(px(8.0))
                                    .right(px(12.0))
                                    .w(px(316.0))
                                    .px(px(8.0))
                                    .py(px(5.0))
                                    .rounded(px(9.0))
                                    .bg(bar_bg)
                                    .border_1()
                                    .border_color(rgb(t.border))
                                    .shadow(vec![BoxShadow {
                                        color: gpui::hsla(0.0, 0.0, 0.0, if t.dark { 0.38 } else { 0.14 }),
                                        offset: point(px(0.0), px(4.0)),
                                        blur_radius: px(12.0),
                                        spread_radius: px(0.0),
                                        inset: false,
                                    }])
                                    .flex()
                                    .items_center()
                                    .gap(px(5.0))
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                    .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w(px(0.0))
                                            .child(search_input),
                                    )
                                    .when(!count_label.is_empty(), |row| {
                                        row.child(
                                            div()
                                                .px(px(4.0))
                                                .text_size(px(11.0))
                                                .text_color(rgb(count_color))
                                                .child(count_label),
                                        )
                                    })
                                    .child(
                                        div()
                                            .id("term-search-prev")
                                            .w(px(22.0))
                                            .h(px(22.0))
                                            .rounded(px(5.0))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .cursor_pointer()
                                            .text_size(px(12.0))
                                            .text_color(rgb(if match_total > 0 { t.text } else { t.text_faint }))
                                            .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.step_terminal_search(false, cx);
                                            }))
                                            .child("↑"),
                                    )
                                    .child(
                                        div()
                                            .id("term-search-next")
                                            .w(px(22.0))
                                            .h(px(22.0))
                                            .rounded(px(5.0))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .cursor_pointer()
                                            .text_size(px(12.0))
                                            .text_color(rgb(if match_total > 0 { t.text } else { t.text_faint }))
                                            .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.step_terminal_search(true, cx);
                                            }))
                                            .child("↓"),
                                    )
                                    .child(
                                        div()
                                            .id("term-search-close")
                                            .w(px(22.0))
                                            .h(px(22.0))
                                            .rounded(px(5.0))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .cursor_pointer()
                                            .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.close_terminal_search(cx);
                                            }))
                                            .child(icon_close(t.text_dim, 12.0)),
                                    ),
                            )
                        },
                    ),
            )
            // 5-zone pane drop preview overlay (Left / Right / Top / Bottom split, or Center swap)
            .when_some(drop_preview_zone, |el, zone| {
                let (zone_label, box_el) = match zone {
                    PaneDropZone::Left => (
                        lang.pick("Split Left", "左侧分屏"),
                        div().absolute().left(px(6.0)).top(px(6.0)).bottom(px(6.0)).w(relative(0.48)),
                    ),
                    PaneDropZone::Right => (
                        lang.pick("Split Right", "右侧分屏"),
                        div().absolute().right(px(6.0)).top(px(6.0)).bottom(px(6.0)).w(relative(0.48)),
                    ),
                    PaneDropZone::Top => (
                        lang.pick("Split Top", "上方分屏"),
                        div().absolute().left(px(6.0)).right(px(6.0)).top(px(6.0)).h(relative(0.48)),
                    ),
                    PaneDropZone::Bottom => (
                        lang.pick("Split Bottom", "下方分屏"),
                        div().absolute().left(px(6.0)).right(px(6.0)).bottom(px(6.0)).h(relative(0.48)),
                    ),
                    PaneDropZone::Center => (
                        lang.pick("Swap Panes", "交换窗格"),
                        div().absolute().inset(px(8.0)),
                    ),
                };
                el.child(
                    box_el
                        .rounded(px(9.0))
                        .bg(rgba((t.accent << 8) | 0x26))
                        .border_2()
                        .border_color(rgb(t.accent))
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(
                            div()
                                .px(px(10.0))
                                .py(px(4.0))
                                .rounded(px(999.0))
                                .bg(rgb(t.accent))
                                .text_size(px(11.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(0xFFFFFF))
                                .child(zone_label),
                        ),
                )
            })
            // Interactive edge & corner resize handles when floating (Right, Left, Bottom, SW, SE)
            .when(is_floating, |el| {
                let start_b = floating_bounds.unwrap_or([0.15, 0.12, 0.68, 0.72]);
                let make_res_handler = |mode: FloatingDragMode| {
                    let hid_r = hid_drag_res.clone();
                    let sid_r = sid_drag_res.clone();
                    let wid_r = wid_drag_res.clone();
                    let bid_r = bid_drag_res.clone();
                    let lid_r = lid_drag_res.clone();
                    cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                        cx.stop_propagation();
                        if let Some(ref lid) = lid_r {
                            this.backend.send(HostCommand::RaiseLayer {
                                host_id: hid_r.clone(),
                                session_id: sid_r.clone(),
                                layer_id: lid.clone(),
                            });
                            this.floating_drag = Some(FloatingDragState {
                                host_id: hid_r.clone(),
                                session_id: sid_r.clone(),
                                window_id: wid_r.clone(),
                                layer_id: lid.clone(),
                                mode,
                                start_mouse: ev.position,
                                start_bounds: start_b,
                                live_bounds: start_b,
                                dirty: false,
                            });
                        }
                        this.focus_pane(hid_r.clone(), sid_r.clone(), wid_r.clone(), bid_r.clone(), cx);
                    })
                };
                el.child(
                    // Right edge resize strip
                    div()
                        .id(SharedString::from(format!("float-resize-e-{bid}")))
                        .absolute()
                        .right_0()
                        .top(px(36.0))
                        .bottom(px(16.0))
                        .w(px(6.0))
                        .cursor_ew_resize()
                        .on_mouse_down(MouseButton::Left, make_res_handler(FloatingDragMode::ResizeE)),
                )
                .child(
                    // Left edge resize strip
                    div()
                        .id(SharedString::from(format!("float-resize-w-{bid}")))
                        .absolute()
                        .left_0()
                        .top(px(36.0))
                        .bottom(px(16.0))
                        .w(px(6.0))
                        .cursor_ew_resize()
                        .on_mouse_down(MouseButton::Left, make_res_handler(FloatingDragMode::ResizeW)),
                )
                .child(
                    // Bottom edge resize strip
                    div()
                        .id(SharedString::from(format!("float-resize-s-{bid}")))
                        .absolute()
                        .bottom_0()
                        .left(px(16.0))
                        .right(px(16.0))
                        .h(px(6.0))
                        .cursor_ns_resize()
                        .on_mouse_down(MouseButton::Left, make_res_handler(FloatingDragMode::ResizeS)),
                )
                .child(
                    // Bottom-left corner resize handle
                    div()
                        .id(SharedString::from(format!("float-resize-sw-{bid}")))
                        .absolute()
                        .left_0()
                        .bottom_0()
                        .w(px(16.0))
                        .h(px(16.0))
                        .cursor_nesw_resize()
                        .on_mouse_down(MouseButton::Left, make_res_handler(FloatingDragMode::ResizeSW)),
                )
                .child(
                    // Bottom-right corner resize grip
                    div()
                        .id(SharedString::from(format!("float-resize-{bid}")))
                        .absolute()
                        .right(px(1.0))
                        .bottom(px(1.0))
                        .w(px(16.0))
                        .h(px(16.0))
                        .cursor_nwse_resize()
                        .flex()
                        .items_end()
                        .justify_end()
                        .pr(px(3.0))
                        .pb(px(3.0))
                        .on_mouse_down(MouseButton::Left, make_res_handler(FloatingDragMode::ResizeSE))
                        .child(
                            div()
                                .w(px(7.0))
                                .h(px(7.0))
                                .border_r_2()
                                .border_b_2()
                                .rounded_br(px(2.0))
                                .border_color(rgb(t.text_faint)),
                        ),
                )
            });

        if is_closing_pane {
            div()
                .size_full()
                .child(card)
                .with_animation(
                    SharedString::from(format!("pane-out-{hid}-{bid}")),
                    Animation::new(Duration::from_millis(130)).with_easing(ease_out_quint()),
                    |el, d| el.p(px(10.0 * d)).opacity(1.0 - d),
                )
                .into_any_element()
        } else if is_entering_pane {
            div()
                .size_full()
                .child(card)
                .with_animation(
                    SharedString::from(format!("pane-in-{hid}-{bid}")),
                    Animation::new(Duration::from_millis(200)).with_easing(ease_out_quint()),
                    |el, d| el.p(px(10.0 * (1.0 - d))).opacity(0.25 + 0.75 * d),
                )
                .into_any_element()
        } else if let Some(seq) = moved_seq {
            div()
                .size_full()
                .child(card)
                .with_animation(
                    SharedString::from(format!("pane-move-{hid}-{bid}-{seq}")),
                    Animation::new(Duration::from_millis(210)).with_easing(ease_out_quint()),
                    |el, d| el.p(px(8.0 * (1.0 - d))).opacity(0.6 + 0.4 * d),
                )
                .into_any_element()
        } else {
            card.into_any_element()
        }
    }

    // ---- Settings Modal (Appearance/Themes + Host Management) ----

    fn render_settings_modal(&self, tab: SettingsTab, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.theme;
        let lang = self.lang();
        let first_online_rex_host = self
            .snapshots
            .iter()
            .find(|h| h.status == ConnStatus::Online && h.config.backend == HostBackend::Rex)
            .map(|h| h.config.id.clone());
        let show_add_local_herdr = local_herdr_available()
            && !self.snapshots.iter().any(|h| {
                h.config.backend == HostBackend::HerdrCore && h.config.url.starts_with("local://")
            });

        let content: AnyElement = match tab {
            SettingsTab::General => {
                let current_lang = self.config.language.clone();
                let copy_on_select = self.config.copy_on_select;
                let lang_open = self.language_dropdown_open;
                let lang_options = [
                    ("auto", lang.pick("Auto (System)", "跟随系统")),
                    ("en", "English"),
                    ("zh", "简体中文"),
                ];
                let active_lang_label = lang_options
                    .iter()
                    .find(|(code, _)| *code == current_lang.as_str())
                    .map(|(_, lbl)| *lbl)
                    .unwrap_or_else(|| lang.pick("Auto (System)", "跟随系统"));

                div()
                    .relative()
                    .flex_1()
                    .min_w(px(0.0))
                    .h_full()
                    .child(
                        div()
                            .id("settings-general-scroll")
                            .size_full()
                            .overflow_y_scroll()
                            .overflow_x_hidden()
                            .p(px(20.0))
                            .flex()
                            .flex_col()
                            .gap(px(12.0))
                            // Language dropdown row
                            .child(
                                div()
                                    .w_full()
                                    .p(px(12.0))
                                    .rounded(px(10.0))
                                    .bg(rgb(t.pane_bg))
                                    .border_1()
                                    .border_color(rgb(t.border_subtle))
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(12.0))
                                    .child(
                                        div()
                                            .text_size(px(12.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(rgb(t.text))
                                            .child(lang.pick("Language", "语言")),
                                    )
                                    .child(
                                        div()
                                            .id("lang-dropdown-trigger")
                                            .min_w(px(148.0))
                                            .h(px(30.0))
                                            .px(px(10.0))
                                            .rounded(px(8.0))
                                            .bg(rgb(t.sidebar_bg))
                                            .border_1()
                                            .border_color(rgb(if lang_open { t.accent } else { t.border }))
                                            .cursor_pointer()
                                            .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                            .flex()
                                            .items_center()
                                            .justify_between()
                                            .gap(px(8.0))
                                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.language_dropdown_open = !this.language_dropdown_open;
                                                cx.notify();
                                            }))
                                            .child(
                                                div()
                                                    .text_size(px(12.0))
                                                    .text_color(rgb(t.text))
                                                    .child(active_lang_label),
                                            )
                                            .child(icon_arrow_down(t.text_dim, 12.0)),
                                    ),
                            )
                            // Copy on select toggle
                            .child(
                                div()
                                    .w_full()
                                    .p(px(12.0))
                                    .rounded(px(10.0))
                                    .bg(rgb(t.pane_bg))
                                    .border_1()
                                    .border_color(rgb(t.border_subtle))
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(12.0))
                                    .child(
                                        div()
                                            .flex()
                                            .flex_col()
                                            .child(
                                                div()
                                                    .text_size(px(12.5))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(rgb(t.text))
                                                    .child(lang.pick("Copy on select", "选中时自动复制")),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(11.0))
                                                    .text_color(rgb(t.text_dim))
                                                    .child(lang.pick(
                                                        "Automatically copy selected terminal text to clipboard",
                                                        "鼠标拖动选中终端文本后自动复制到剪贴板",
                                                    )),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .id("toggle-copy-on-select")
                                            .w(px(40.0))
                                            .h(px(22.0))
                                            .p(px(2.0))
                                            .rounded(px(999.0))
                                            .bg(rgb(if copy_on_select { t.accent } else { t.sidebar_active }))
                                            .border_1()
                                            .border_color(rgb(if copy_on_select { t.accent } else { t.border }))
                                            .cursor_pointer()
                                            .flex()
                                            .items_center()
                                            .when(copy_on_select, |el| el.justify_end())
                                            .when(!copy_on_select, |el| el.justify_start())
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.toggle_copy_on_select(cx);
                                            }))
                                            .child(
                                                div()
                                                    .w(px(16.0))
                                                    .h(px(16.0))
                                                    .rounded(px(999.0))
                                                    .bg(rgb(0xFFFFFF))
                                                    .shadow_xs(),
                                            ),
                                    ),
                            )
                            // Desktop Notifications card
                            .child({
                                let notify_blocked = self.config.notify_on_blocked;
                                let notify_done = self.config.notify_on_done;
                                div()
                                    .w_full()
                                    .p(px(12.0))
                                    .rounded(px(10.0))
                                    .bg(rgb(t.pane_bg))
                                    .border_1()
                                    .border_color(rgb(t.border_subtle))
                                    .flex()
                                    .flex_col()
                                    .gap(px(10.0))
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .justify_between()
                                            .gap(px(12.0))
                                            .child(
                                                div()
                                                    .flex()
                                                    .flex_col()
                                                    .child(
                                                        div()
                                                            .text_size(px(12.5))
                                                            .font_weight(FontWeight::MEDIUM)
                                                            .text_color(rgb(t.text))
                                                            .child(lang.pick(
                                                                "Notify when agent needs input",
                                                                "Agent 等待确认时发送系统通知",
                                                            )),
                                                    )
                                                    .child(
                                                        div()
                                                            .text_size(px(11.0))
                                                            .text_color(rgb(t.text_dim))
                                                            .child(lang.pick(
                                                                "Send a desktop notification when unfocused and an agent asks a question",
                                                                "窗口处于后台时，Agent 提问或需要审批时弹出桌面通知",
                                                            )),
                                                    ),
                                            )
                                            .child(
                                                div()
                                                    .id("toggle-notify-blocked")
                                                    .w(px(40.0))
                                                    .h(px(22.0))
                                                    .p(px(2.0))
                                                    .rounded(px(999.0))
                                                    .bg(rgb(if notify_blocked { t.accent } else { t.sidebar_active }))
                                                    .border_1()
                                                    .border_color(rgb(if notify_blocked { t.accent } else { t.border }))
                                                    .cursor_pointer()
                                                    .flex()
                                                    .items_center()
                                                    .when(notify_blocked, |el| el.justify_end())
                                                    .when(!notify_blocked, |el| el.justify_start())
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.config.notify_on_blocked = !this.config.notify_on_blocked;
                                                        let _ = this.config.save();
                                                        cx.notify();
                                                    }))
                                                    .child(
                                                        div()
                                                            .w(px(16.0))
                                                            .h(px(16.0))
                                                            .rounded(px(999.0))
                                                            .bg(rgb(0xFFFFFF))
                                                            .shadow_xs(),
                                                    ),
                                            ),
                                    )
                                    .child(div().w_full().h(px(1.0)).bg(rgb(t.border_subtle)))
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .justify_between()
                                            .gap(px(12.0))
                                            .child(
                                                div()
                                                    .flex()
                                                    .flex_col()
                                                    .child(
                                                        div()
                                                            .text_size(px(12.5))
                                                            .font_weight(FontWeight::MEDIUM)
                                                            .text_color(rgb(t.text))
                                                            .child(lang.pick(
                                                                "Notify when task completes",
                                                                "任务完成时发送系统通知",
                                                            )),
                                                    )
                                                    .child(
                                                        div()
                                                            .text_size(px(11.0))
                                                            .text_color(rgb(t.text_dim))
                                                            .child(lang.pick(
                                                                "Send a desktop notification when unfocused and an agent finishes",
                                                                "窗口处于后台时，Agent 完成任务时弹出桌面通知",
                                                            )),
                                                    ),
                                            )
                                            .child(
                                                div()
                                                    .id("toggle-notify-done")
                                                    .w(px(40.0))
                                                    .h(px(22.0))
                                                    .p(px(2.0))
                                                    .rounded(px(999.0))
                                                    .bg(rgb(if notify_done { t.accent } else { t.sidebar_active }))
                                                    .border_1()
                                                    .border_color(rgb(if notify_done { t.accent } else { t.border }))
                                                    .cursor_pointer()
                                                    .flex()
                                                    .items_center()
                                                    .when(notify_done, |el| el.justify_end())
                                                    .when(!notify_done, |el| el.justify_start())
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.config.notify_on_done = !this.config.notify_on_done;
                                                        let _ = this.config.save();
                                                        cx.notify();
                                                    }))
                                                    .child(
                                                        div()
                                                            .w(px(16.0))
                                                            .h(px(16.0))
                                                            .rounded(px(999.0))
                                                            .bg(rgb(0xFFFFFF))
                                                            .shadow_xs(),
                                                    ),
                                            ),
                                    )
                            })
                            // Software Update (GitHub OTA) card
                            .child({
                                let auto_update = self.config.auto_check_updates;
                                let ignore_tls = self.config.update_ignore_tls_errors;
                                let update_repo = self.config.update_repo.clone();
                                let upd_status = self.update_status.clone();
                                let busy = matches!(
                                    upd_status,
                                    UpdateStatus::Checking | UpdateStatus::Installing(_)
                                );
                                let (status_text, status_color) = match &upd_status {
                                    UpdateStatus::Idle => (
                                        format!(
                                            "{} v{CURRENT_VERSION} · {update_repo}",
                                            lang.pick("Current version", "当前版本")
                                        ),
                                        t.text_dim,
                                    ),
                                    UpdateStatus::Checking => (
                                        lang.pick(
                                            "Checking GitHub Releases…",
                                            "正在从 GitHub Releases 检查更新…",
                                        )
                                        .to_string(),
                                        t.text_dim,
                                    ),
                                    UpdateStatus::UpToDate { latest } => (
                                        format!(
                                            "{} (v{latest})",
                                            lang.pick("You're up to date", "已是最新版本")
                                        ),
                                        t.online,
                                    ),
                                    UpdateStatus::Available(u) => {
                                        let mb = (u.asset_size as f64) / (1024.0 * 1024.0);
                                        let sz = if u.asset_size > 0 {
                                            format!(" · {mb:.1} MB")
                                        } else {
                                            String::new()
                                        };
                                        (
                                            format!(
                                                "{} v{} ({}{sz})",
                                                lang.pick("Update available:", "发现新版本："),
                                                u.version,
                                                u.asset_name
                                            ),
                                            t.accent,
                                        )
                                    }
                                    UpdateStatus::Installing(stage) => {
                                        let s = match stage {
                                            UpdateInstallStage::Downloading => lang.pick(
                                                "Downloading update from GitHub…",
                                                "正在从 GitHub 下载更新包…",
                                            ),
                                            UpdateInstallStage::Verifying => lang.pick(
                                                "Verifying SHA-256 checksum…",
                                                "正在校验 SHA-256 完整性…",
                                            ),
                                            UpdateInstallStage::Extracting => lang.pick(
                                                "Extracting update archive…",
                                                "正在解压更新包…",
                                            ),
                                            UpdateInstallStage::Installing => lang.pick(
                                                "Installing update and restarting…",
                                                "正在安装更新并重启 Retty…",
                                            ),
                                        };
                                        (s.to_string(), t.accent)
                                    }
                                    UpdateStatus::Error(err) => (err.clone(), t.error),
                                };
                                let available_update = match &upd_status {
                                    UpdateStatus::Available(u) => Some(u.clone()),
                                    _ => None,
                                };
                                let release_notes = available_update
                                    .as_ref()
                                    .map(|u| u.notes.clone())
                                    .filter(|n| !n.is_empty());

                                div()
                                    .w_full()
                                    .rounded(px(12.0))
                                    .bg(rgb(t.pane_bg))
                                    .border_1()
                                    .border_color(rgb(t.border_subtle))
                                    .flex()
                                    .flex_col()
                                    .child(
                                        div()
                                            .px(px(14.0))
                                            .py(px(12.0))
                                            .flex()
                                            .items_center()
                                            .justify_between()
                                            .gap(px(12.0))
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w(px(0.0))
                                                    .flex()
                                                    .flex_col()
                                                    .gap(px(2.0))
                                                    .child(
                                                        div()
                                                            .text_size(px(12.5))
                                                            .font_weight(FontWeight::MEDIUM)
                                                            .text_color(rgb(t.text))
                                                            .child(lang.pick("Software Update", "软件更新 (OTA)")),
                                                    )
                                                    .child(
                                                        div()
                                                            .text_size(px(11.0))
                                                            .text_color(rgb(status_color))
                                                            .child(status_text),
                                                    ),
                                            )
                                            .child(
                                                div()
                                                    .flex_shrink_0()
                                                    .flex()
                                                    .items_center()
                                                    .gap(px(6.0))
                                                    .when_some(available_update, |el, upd| {
                                                        el.child(
                                                            div()
                                                                .id("btn-install-update")
                                                                .px(px(11.0))
                                                                .py(px(5.0))
                                                                .rounded(px(7.0))
                                                                .bg(rgb(t.accent))
                                                                .text_size(px(11.5))
                                                                .font_weight(FontWeight::MEDIUM)
                                                                .text_color(rgb(0xFFFFFF))
                                                                .cursor_pointer()
                                                                .hover(|s| s.opacity(0.9))
                                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                                    this.install_available_update(upd.clone(), cx);
                                                                }))
                                                                .child(lang.pick("Download & Install", "下载并安装")),
                                                        )
                                                    })
                                                    .child(
                                                        div()
                                                            .id("btn-check-updates")
                                                            .px(px(10.0))
                                                            .py(px(5.0))
                                                            .rounded(px(7.0))
                                                            .bg(rgb(t.sidebar_bg))
                                                            .border_1()
                                                            .border_color(rgb(t.border))
                                                            .text_size(px(11.5))
                                                            .text_color(rgb(if busy { t.text_faint } else { t.text }))
                                                            .when(!busy, |el| {
                                                                el.cursor_pointer()
                                                                    .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                                        this.check_for_updates(false, cx);
                                                                    }))
                                                            })
                                                            .child(if matches!(upd_status, UpdateStatus::Checking) {
                                                                lang.pick("Checking…", "检查中…")
                                                            } else {
                                                                lang.pick("Check Now", "检查更新")
                                                            }),
                                                    ),
                                            ),
                                    )
                                    .when_some(release_notes, |el, notes| {
                                        let preview: String = notes.lines().take(5).collect::<Vec<_>>().join("\n");
                                        el.child(
                                            div()
                                                .px(px(14.0))
                                                .py(px(8.0))
                                                .border_t_1()
                                                .border_color(rgb(t.border_subtle))
                                                .text_size(px(11.0))
                                                .text_color(rgb(t.text_dim))
                                                .child(preview),
                                        )
                                    })
                                    .child(
                                        div()
                                            .px(px(14.0))
                                            .py(px(10.0))
                                            .border_t_1()
                                            .border_color(rgb(t.border_subtle))
                                            .flex()
                                            .items_center()
                                            .justify_between()
                                            .gap(px(12.0))
                                            .child(
                                                div()
                                                    .text_size(px(11.5))
                                                    .text_color(rgb(t.text_dim))
                                                    .child(lang.pick(
                                                        "Automatically check for updates on startup",
                                                        "启动时自动检查 GitHub 新版本",
                                                    )),
                                            )
                                            .child(
                                                div()
                                                    .id("toggle-auto-update")
                                                    .w(px(36.0))
                                                    .h(px(20.0))
                                                    .p(px(2.0))
                                                    .rounded(px(999.0))
                                                    .bg(rgb(if auto_update { t.accent } else { t.sidebar_active }))
                                                    .border_1()
                                                    .border_color(rgb(if auto_update { t.accent } else { t.border }))
                                                    .cursor_pointer()
                                                    .flex()
                                                    .items_center()
                                                    .when(auto_update, |el| el.justify_end())
                                                    .when(!auto_update, |el| el.justify_start())
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.toggle_auto_check_updates(cx);
                                                    }))
                                                    .child(
                                                        div()
                                                            .w(px(14.0))
                                                            .h(px(14.0))
                                                            .rounded(px(999.0))
                                                            .bg(rgb(0xFFFFFF))
                                                            .shadow_xs(),
                                                    ),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .px(px(14.0))
                                            .py(px(10.0))
                                            .border_t_1()
                                            .border_color(rgb(t.border_subtle))
                                            .flex()
                                            .items_center()
                                            .justify_between()
                                            .gap(px(12.0))
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w(px(0.0))
                                                    .flex()
                                                    .flex_col()
                                                    .gap(px(2.0))
                                                    .child(
                                                        div()
                                                            .text_size(px(11.5))
                                                            .text_color(rgb(t.text_dim))
                                                            .child(lang.pick(
                                                                "Ignore TLS certificate checks",
                                                                "检查/下载更新时忽略证书校验",
                                                            )),
                                                    )
                                                    .child(
                                                        div()
                                                            .text_size(px(10.5))
                                                            .text_color(rgb(t.text_faint))
                                                            .child(lang.pick(
                                                                "Bypass SSL/revocation errors behind corporate MITM proxies",
                                                                "适用于公司代理 / MITM SSL 解密证书环境（跳过证书与吊销检查）",
                                                            )),
                                                    ),
                                            )
                                            .child(
                                                div()
                                                    .id("toggle-update-ignore-tls")
                                                    .flex_shrink_0()
                                                    .w(px(36.0))
                                                    .h(px(20.0))
                                                    .p(px(2.0))
                                                    .rounded(px(999.0))
                                                    .bg(rgb(if ignore_tls { t.accent } else { t.sidebar_active }))
                                                    .border_1()
                                                    .border_color(rgb(if ignore_tls { t.accent } else { t.border }))
                                                    .cursor_pointer()
                                                    .flex()
                                                    .items_center()
                                                    .when(ignore_tls, |el| el.justify_end())
                                                    .when(!ignore_tls, |el| el.justify_start())
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.toggle_update_ignore_tls_errors(cx);
                                                    }))
                                                    .child(
                                                        div()
                                                            .w(px(14.0))
                                                            .h(px(14.0))
                                                            .rounded(px(999.0))
                                                            .bg(rgb(0xFFFFFF))
                                                            .shadow_xs(),
                                                    ),
                                            ),
                                    )
                                    .child({
                                        let has_proxy = self
                                            .config
                                            .update_proxy
                                            .as_deref()
                                            .is_some_and(|s| !s.trim().is_empty());
                                        div()
                                            .px(px(14.0))
                                            .py(px(10.0))
                                            .border_t_1()
                                            .border_color(rgb(t.border_subtle))
                                            .flex()
                                            .items_center()
                                            .justify_between()
                                            .gap(px(12.0))
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w(px(0.0))
                                                    .flex()
                                                    .flex_col()
                                                    .gap(px(2.0))
                                                    .child(
                                                        div()
                                                            .text_size(px(11.5))
                                                            .text_color(rgb(t.text_dim))
                                                            .child(lang.pick("HTTP Proxy", "HTTP 代理")),
                                                    )
                                                    .child(
                                                        div()
                                                            .text_size(px(10.5))
                                                            .text_color(rgb(t.text_faint))
                                                            .child(lang.pick(
                                                                "Proxy for checking & downloading updates (empty = system default)",
                                                                "检查与下载更新时使用的代理（留空则使用系统默认）",
                                                            )),
                                                    ),
                                            )
                                            .child(
                                                div()
                                                    .flex_shrink_0()
                                                    .w(px(228.0))
                                                    .flex()
                                                    .items_center()
                                                    .gap(px(4.0))
                                                    .child(
                                                        div()
                                                            .flex_1()
                                                            .min_w(px(0.0))
                                                            .child(self.update_proxy_input.clone()),
                                                    )
                                                    .when(has_proxy, |el| {
                                                        el.child(
                                                            div()
                                                                .id("clear-update-proxy")
                                                                .flex_shrink_0()
                                                                .w(px(22.0))
                                                                .h(px(22.0))
                                                                .rounded(px(6.0))
                                                                .flex()
                                                                .items_center()
                                                                .justify_center()
                                                                .cursor_pointer()
                                                                .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                                                .tooltip(hover_tooltip(
                                                                    lang.pick("Clear proxy", "清空代理"),
                                                                    None,
                                                                    t,
                                                                ))
                                                                .on_click(cx.listener(|this, _, _, cx| {
                                                                    this.clear_update_proxy(cx);
                                                                }))
                                                                .child(icon_close(t.text_dim, 10.5)),
                                                        )
                                                    }),
                                            )
                                    })
                            }),
                    )
                    // Floating language dropdown menu
                    .when(lang_open, |el| {
                        el.child(
                            div()
                                .id("lang-dropdown-backdrop")
                                .absolute()
                                .inset_0()
                                .occlude()
                                .on_scroll(|_, _, cx| cx.stop_propagation())
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        this.language_dropdown_open = false;
                                        cx.notify();
                                    }),
                                )
                                .child(
                                    div()
                                        .id("lang-dropdown-menu")
                                        .absolute()
                                        .top(px(66.0))
                                        .right(px(32.0))
                                        .w(px(164.0))
                                        .p(px(4.0))
                                        .rounded(px(10.0))
                                        .bg(rgb(t.sidebar_bg))
                                        .border_1()
                                        .border_color(rgb(t.border))
                                        .shadow_lg()
                                        .flex()
                                        .flex_col()
                                        .gap(px(2.0))
                                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                        .children(lang_options.into_iter().map(|(code, label)| {
                                            let active = current_lang == code;
                                            div()
                                                .id(SharedString::from(format!("lang-opt-{code}")))
                                                .px(px(10.0))
                                                .py(px(6.5))
                                                .rounded(px(7.0))
                                                .cursor_pointer()
                                                .when(active, |e| e.bg(rgb(t.sidebar_active)))
                                                .when(!active, |e| e.hover(move |s| s.bg(rgb(t.sidebar_hover))))
                                                .flex()
                                                .items_center()
                                                .justify_between()
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    this.language_dropdown_open = false;
                                                    this.select_language(code, cx);
                                                }))
                                                .child(
                                                    div()
                                                        .text_size(px(12.0))
                                                        .font_weight(if active { FontWeight::MEDIUM } else { FontWeight::NORMAL })
                                                        .text_color(rgb(if active { t.text } else { t.text_dim }))
                                                        .child(label),
                                                )
                                                .when(active, |e| {
                                                    e.child(
                                                        div()
                                                            .text_size(px(11.0))
                                                            .text_color(rgb(t.accent))
                                                            .child("✓"),
                                                    )
                                                })
                                        })),
                                ),
                        )
                    })
                    .into_any_element()
            }
            SettingsTab::Appearance => {
                let current_appearance = self.config.appearance.clone();
                let current_light_id = self.config.light_theme.clone();
                let current_dark_id = self.config.dark_theme.clone();
                let font_size = self.config.font_size;
                let current_font = self.config.font_family.clone();
                let pane_icon_cutout = self.config.pane_icon_cutout;
                let working_effect = self.config.working_icon_effect;

                let render_theme_card =
                    |th: Theme, active: bool, is_dark_slot: bool, t: Theme, cx: &mut Context<Self>| {
                        div()
                            .id(SharedString::from(format!("theme-card-{}", th.id)))
                            .w(px(142.0))
                            .p(px(8.0))
                            .rounded(px(10.0))
                            .bg(rgb(t.pane_bg))
                            .border_1()
                            .border_color(rgb(if active { t.accent } else { t.border }))
                            .cursor_pointer()
                            .flex()
                            .flex_col()
                            .gap(px(6.0))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if is_dark_slot {
                                    this.select_dark_theme(th, cx);
                                } else {
                                    this.select_light_theme(th, cx);
                                }
                            }))
                            .child(
                                div()
                                    .h(px(44.0))
                                    .w_full()
                                    .rounded(px(7.0))
                                    .bg(rgb(th.sidebar_bg))
                                    .border_1()
                                    .border_color(rgb(th.border_subtle))
                                    .p(px(4.0))
                                    .flex()
                                    .gap(px(4.0))
                                    .child(
                                        div()
                                            .w(px(30.0))
                                            .h_full()
                                            .flex()
                                            .flex_col()
                                            .gap(px(3.0))
                                            .child(div().h(px(6.0)).w_full().rounded(px(3.0)).bg(rgb(th.sidebar_active)))
                                            .child(div().h(px(5.0)).w(px(22.0)).rounded(px(2.0)).bg(rgb(th.sidebar_hover))),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .h_full()
                                            .rounded(px(5.0))
                                            .bg(rgb(th.pane_bg))
                                            .p(px(4.0))
                                            .flex()
                                            .flex_col()
                                            .gap(px(3.0))
                                            .child(div().h(px(4.0)).w(px(46.0)).rounded(px(2.0)).bg(rgb(th.accent)))
                                            .child(div().h(px(4.0)).w(px(64.0)).rounded(px(2.0)).bg(rgb(th.text_dim))),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .child(
                                        div()
                                            .text_size(px(11.5))
                                            .font_weight(if active { FontWeight::SEMIBOLD } else { FontWeight::NORMAL })
                                            .text_color(rgb(t.text))
                                            .child(th.name),
                                    )
                                    .when(active, |el| {
                                        el.child(div().text_size(px(11.0)).text_color(rgb(t.accent)).child("✓"))
                                    }),
                            )
                    };

                div()
                    .id("settings-appearance-scroll")
                    .flex_1()
                    .h_full()
                    .min_w(px(0.0))
                    .min_h(px(0.0))
                    .overflow_y_scroll()
                    .overflow_x_hidden()
                    .p(px(20.0))
                    .flex()
                    .flex_col()
                    .gap(px(16.0))
                    // Appearance mode selector (Auto / Light / Dark)
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .flex_col()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .text_size(px(13.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(t.text))
                                    .child(lang.pick("Appearance", "外观模式")),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .gap(px(6.0))
                                    .children(
                                        [
                                            ("auto", lang.pick("Auto (System)", "跟随系统")),
                                            ("light", lang.pick("☀  Light", "☀  浅色")),
                                            ("dark", lang.pick("☾  Dark", "☾  深色")),
                                        ]
                                        .into_iter()
                                        .map(|(mode, label)| {
                                            let active = current_appearance == mode;
                                            div()
                                                .id(SharedString::from(format!("appear-{mode}")))
                                                .px(px(11.0))
                                                .py(px(6.0))
                                                .rounded(px(8.0))
                                                .bg(rgb(if active { t.sidebar_active } else { t.pane_bg }))
                                                .border_1()
                                                .border_color(rgb(if active { t.accent } else { t.border_subtle }))
                                                .text_size(px(12.0))
                                                .text_color(rgb(if active { t.text } else { t.text_dim }))
                                                .cursor_pointer()
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    this.select_appearance(mode, cx);
                                                }))
                                                .child(label)
                                        }),
                                    ),
                            ),
                    )
                    // Separate Light Theme picker
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .flex_col()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.0))
                                    .child(
                                        div()
                                            .text_size(px(13.0))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(t.text))
                                            .child(lang.pick("Light Theme", "浅色主题")),
                                    )
                                    .when(!self.theme.dark, |el| {
                                        el.child(
                                            div()
                                                .px(px(6.0))
                                                .py(px(1.0))
                                                .rounded(px(99.0))
                                                .bg(rgba(t.accent_soft))
                                                .text_size(px(10.0))
                                                .text_color(rgb(t.accent))
                                                .child(lang.pick("Active", "当前使用")),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .gap(px(10.0))
                                    .children(Theme::LIGHT_THEMES.iter().copied().map(|th| {
                                        render_theme_card(th, th.id == current_light_id, false, t, cx)
                                    })),
                            ),
                    )
                    // Separate Dark Theme picker
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .flex_col()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.0))
                                    .child(
                                        div()
                                            .text_size(px(13.0))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(t.text))
                                            .child(lang.pick("Dark Theme", "深色主题")),
                                    )
                                    .when(self.theme.dark, |el| {
                                        el.child(
                                            div()
                                                .px(px(6.0))
                                                .py(px(1.0))
                                                .rounded(px(99.0))
                                                .bg(rgba(t.accent_soft))
                                                .text_size(px(10.0))
                                                .text_color(rgb(t.accent))
                                                .child(lang.pick("Active", "当前使用")),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .gap(px(10.0))
                                    .children(Theme::DARK_THEMES.iter().copied().map(|th| {
                                        render_theme_card(th, th.id == current_dark_id, true, t, cx)
                                    })),
                            ),
                    )
                    // Pane corner cutout toggle
                    .child(
                        div()
                            .w_full()
                            .p(px(12.0))
                            .rounded(px(10.0))
                            .bg(rgb(t.pane_bg))
                            .border_1()
                            .border_color(rgb(t.border_subtle))
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(12.0))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .flex()
                                    .flex_col()
                                    .child(
                                        div()
                                            .text_size(px(12.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(rgb(t.text))
                                            .child(lang.pick(
                                                "Pane corner icon cutout",
                                                "窗格左上角图标绕行",
                                            )),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(11.0))
                                            .text_color(rgb(t.text_dim))
                                            .child(lang.pick(
                                                "Curve the pane border smoothly around the top-left icon",
                                                "窗格边框与阴影绕过左上角图标，关闭则使用常规圆角标题栏",
                                            )),
                                    ),
                            )
                            .child(
                                div()
                                    .id("toggle-pane-cutout")
                                    .w(px(38.0))
                                    .h(px(22.0))
                                    .p(px(2.0))
                                    .rounded(px(999.0))
                                    .bg(rgb(if pane_icon_cutout {
                                        t.accent
                                    } else {
                                        t.sidebar_hover
                                    }))
                                    .flex()
                                    .items_center()
                                    .when(pane_icon_cutout, |el| el.justify_end())
                                    .cursor_pointer()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.config.pane_icon_cutout =
                                            !this.config.pane_icon_cutout;
                                        let _ = this.config.save();
                                        cx.notify();
                                    }))
                                    .child(
                                        div()
                                            .w(px(18.0))
                                            .h(px(18.0))
                                            .rounded(px(999.0))
                                            .bg(rgb(0xFFFFFF))
                                            .shadow_xs(),
                                    ),
                            ),
                    )
                    // Working icon glow style (Orbiting Comet / Breathing Ring / Off)
                    .child(
                        div()
                            .w_full()
                            .p(px(12.0))
                            .rounded(px(10.0))
                            .bg(rgb(t.pane_bg))
                            .border_1()
                            .border_color(rgb(t.border_subtle))
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(12.0))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .flex()
                                    .flex_col()
                                    .child(
                                        div()
                                            .text_size(px(12.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(rgb(t.text))
                                            .child(lang.pick(
                                                "Working icon glow",
                                                "运行态图标光效",
                                            )),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(11.0))
                                            .text_color(rgb(t.text_dim))
                                            .child(lang.pick(
                                                "Animated brand-colored indicator around active pane icons",
                                                "窗格运行中时图标外圈的品牌色动态光效",
                                            )),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .p(px(2.5))
                                    .rounded(px(8.0))
                                    .bg(rgb(t.sidebar_hover))
                                    .gap(px(2.0))
                                    .children(
                                        [
                                            (
                                                WorkingIconEffect::Comet,
                                                "glow-comet",
                                                lang.pick("Comet", "旋转光尾"),
                                            ),
                                            (
                                                WorkingIconEffect::Breathe,
                                                "glow-breathe",
                                                lang.pick("Breathing", "整圈呼吸灯"),
                                            ),
                                            (
                                                WorkingIconEffect::Off,
                                                "glow-off",
                                                lang.pick("Off", "关闭"),
                                            ),
                                        ]
                                        .into_iter()
                                        .map(|(mode, id, label)| {
                                            let active = working_effect == mode;
                                            div()
                                                .id(id)
                                                .px(px(9.0))
                                                .py(px(4.5))
                                                .rounded(px(6.0))
                                                .when(active, |el| el.bg(rgb(t.pane_bg)).shadow_xs())
                                                .text_size(px(11.5))
                                                .font_weight(if active {
                                                    FontWeight::MEDIUM
                                                } else {
                                                    FontWeight::NORMAL
                                                })
                                                .text_color(rgb(if active {
                                                    t.text
                                                } else {
                                                    t.text_dim
                                                }))
                                                .cursor_pointer()
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    this.config.working_icon_effect = mode;
                                                    let _ = this.config.save();
                                                    cx.notify();
                                                }))
                                                .child(label)
                                        }),
                                    ),
                            ),
                    )
                    // Font size stepper
                    .child(
                        div()
                            .w_full()
                            .p(px(12.0))
                            .rounded(px(10.0))
                            .bg(rgb(t.pane_bg))
                            .border_1()
                            .border_color(rgb(t.border_subtle))
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .child(div().text_size(px(12.5)).font_weight(FontWeight::MEDIUM).text_color(rgb(t.text)).child(lang.pick("Font size", "字体大小")))
                                    .child(div().text_size(px(11.0)).text_color(rgb(t.text_dim)).child(lang.pick("Use ⌘+ / ⌘- anytime to zoom", "随时可用 ⌘+ / ⌘- 缩放"))),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.0))
                                    .child(
                                        div()
                                            .id("font-dec")
                                            .w(px(28.0))
                                            .h(px(26.0))
                                            .rounded(px(7.0))
                                            .bg(rgb(t.sidebar_hover))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .text_color(rgb(t.text))
                                            .cursor_pointer()
                                            .on_click(cx.listener(|this, _, _, cx| this.step_font_size(-1.0, cx)))
                                            .child("−"),
                                    )
                                    .child(
                                        div()
                                            .w(px(44.0))
                                            .flex()
                                            .justify_center()
                                            .text_size(px(12.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(rgb(t.text))
                                            .child(format!("{} px", font_size.round() as i32)),
                                    )
                                    .child(
                                        div()
                                            .id("font-inc")
                                            .w(px(28.0))
                                            .h(px(26.0))
                                            .rounded(px(7.0))
                                            .bg(rgb(t.sidebar_hover))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .text_color(rgb(t.text))
                                            .cursor_pointer()
                                            .on_click(cx.listener(|this, _, _, cx| this.step_font_size(1.0, cx)))
                                            .child("+"),
                                    ),
                            ),
                    )
                    // Font family pills
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .flex_col()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .text_size(px(13.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(t.text))
                                    .child(lang.pick("Terminal Font", "终端字体")),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .gap(px(6.0))
                                    .children(FONT_CHOICES.iter().copied().map(|fam| {
                                        let active = current_font == fam;
                                        div()
                                            .id(SharedString::from(format!("font-{fam}")))
                                            .px(px(11.0))
                                            .py(px(6.0))
                                            .rounded(px(8.0))
                                            .bg(rgb(if active { t.sidebar_active } else { t.pane_bg }))
                                            .border_1()
                                            .border_color(rgb(if active { t.accent } else { t.border_subtle }))
                                            .text_size(px(12.0))
                                            .text_color(rgb(if active { t.text } else { t.text_dim }))
                                            .cursor_pointer()
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.select_font_family(fam, cx);
                                            }))
                                            .child(fam)
                                    })),
                            ),
                    )
                    .into_any_element()
            }
            SettingsTab::Shortcuts => {
                let recording = self.recording_shortcut;
                let conflict = self.shortcut_conflict.clone();
                let categories = ["Tabs & Panes", "Sessions & Hosts", "View & App"];

                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .h_full()
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    // Header with Reset Defaults button
                    .child(
                        div()
                            .px(px(20.0))
                            .pt(px(16.0))
                            .pb(px(10.0))
                            .border_b_1()
                            .border_color(rgb(t.border_subtle))
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(2.0))
                                    .child(
                                        div()
                                            .text_size(px(13.5))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(t.text))
                                            .child(lang.pick("Keyboard Shortcuts", "快捷键")),
                                    )
                                    .when(recording.is_some(), |el| {
                                        el.child(
                                            div()
                                                .text_size(px(11.0))
                                                .text_color(rgb(t.accent))
                                                .child(lang.pick(
                                                    "Press key combo · ⌫ Remove · Esc Cancel",
                                                    "按下组合键 · ⌫ 删除 · Esc 取消",
                                                )),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .id("settings-reset-shortcuts")
                                    .px(px(9.0))
                                    .py(px(5.0))
                                    .rounded(px(7.0))
                                    .bg(rgb(t.pane_bg))
                                    .border_1()
                                    .border_color(rgb(t.border_subtle))
                                    .text_size(px(11.5))
                                    .text_color(rgb(t.text_dim))
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(rgb(t.sidebar_hover)).text_color(rgb(t.text)))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.config.keybindings.clear();
                                        this.recording_shortcut = None;
                                        this.shortcut_conflict = None;
                                        let mut disk = AppConfig::load();
                                        disk.keybindings.clear();
                                        let _ = disk.save();
                                        cx.notify();
                                    }))
                                    .child(lang.pick("Reset Defaults", "恢复默认")),
                            ),
                    )
                    // Inline conflict banner when newly recorded shortcut collides
                    .when_some(conflict, |el, pending| {
                        let conflict_names: String = pending
                            .conflicts
                            .iter()
                            .map(|a| lang.action_title(*a))
                            .collect::<Vec<_>>()
                            .join(", ");
                        let sc_display = pending.shortcut.display_caps().join("");
                        let p_ok = pending.clone();
                        el.child(
                            div()
                                .mx(px(20.0))
                                .mt(px(10.0))
                                .px(px(12.0))
                                .py(px(9.0))
                                .rounded(px(9.0))
                                .bg(rgba((t.blocked << 8) | 0x1A))
                                .border_1()
                                .border_color(rgba((t.blocked << 8) | 0x60))
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(px(8.0))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.0))
                                        .text_size(px(11.5))
                                        .text_color(rgb(t.text))
                                        .child(if lang == Lang::Zh {
                                            format!("{sc_display} 已被「{conflict_names}」占用，是否替换？")
                                        } else {
                                            format!("{sc_display} is already used by {conflict_names}. Replace?")
                                        }),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(6.0))
                                        .child(
                                            div()
                                                .id("settings-conflict-cancel")
                                                .px(px(8.0))
                                                .py(px(4.0))
                                                .rounded(px(6.0))
                                                .bg(rgb(t.pane_bg))
                                                .text_size(px(11.0))
                                                .text_color(rgb(t.text_dim))
                                                .cursor_pointer()
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.shortcut_conflict = None;
                                                    cx.notify();
                                                }))
                                                .child(lang.pick("Cancel", "取消")),
                                        )
                                        .child(
                                            div()
                                                .id("settings-conflict-confirm")
                                                .px(px(9.0))
                                                .py(px(4.0))
                                                .rounded(px(6.0))
                                                .bg(rgb(t.accent))
                                                .text_size(px(11.0))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(rgb(0xFFFFFF))
                                                .cursor_pointer()
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    this.config.assign_shortcut(
                                                        p_ok.target_action,
                                                        p_ok.replace_idx,
                                                        p_ok.shortcut.clone(),
                                                        true,
                                                    );
                                                    let _ = this.config.save();
                                                    this.shortcut_conflict = None;
                                                    cx.notify();
                                                }))
                                                .child(lang.pick("Replace", "替换绑定")),
                                        ),
                                ),
                        )
                    })
                    // Scrollable categorized action rows
                    .child(
                        div()
                            .id("settings-shortcuts-scroll")
                            .flex_1()
                            .min_h(px(0.0))
                            .overflow_y_scroll()
                            .overflow_x_hidden()
                            .px(px(20.0))
                            .py(px(14.0))
                            .flex()
                            .flex_col()
                            .gap(px(14.0))
                            // Windows/Linux shortcut preset selector (Rex default vs Mac-like Alt) — hidden on macOS
                            .when(!cfg!(target_os = "macos"), |el| {
                                el.child({
                                    let cur_preset = self.config.windows_shortcut_preset;
                                div()
                                    .w_full()
                                    .px(px(12.0))
                                    .py(px(10.0))
                                    .rounded(px(10.0))
                                    .bg(rgb(t.pane_bg))
                                    .border_1()
                                    .border_color(rgb(t.border_subtle))
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(12.0))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w(px(0.0))
                                            .flex()
                                            .flex_col()
                                            .gap(px(2.0))
                                            .child(
                                                div()
                                                    .text_size(px(12.0))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(rgb(t.text))
                                                    .child(lang.pick(
                                                        "Windows / Linux Shortcut Preset",
                                                        "Windows / Linux 快捷键预设",
                                                    )),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(10.5))
                                                    .text_color(rgb(t.text_dim))
                                                    .child(lang.pick(
                                                        "Rex Default uses Ctrl+Shift; Alt preset replaces Cmd with Alt (Alt+T, Alt+W, Alt+1–9, Alt+C/V) to avoid terminal Ctrl conflicts",
                                                        "默认与 Rex Windows 一致（Ctrl+Shift）；Alt 方案将 Cmd 映射为 Alt（Alt+T/W/1~9/C/V），避免终端 Ctrl 冲突并与 macOS 保持一致",
                                                    )),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .flex_shrink_0()
                                            .p(px(2.5))
                                            .rounded(px(8.0))
                                            .bg(rgb(t.sidebar_bg))
                                            .border_1()
                                            .border_color(rgb(t.border_subtle))
                                            .flex()
                                            .items_center()
                                            .gap(px(2.0))
                                            .children(
                                                [
                                                    (
                                                        WindowsShortcutPreset::Rex,
                                                        lang.pick("Rex Default", "Rex 默认"),
                                                        "win-preset-rex",
                                                    ),
                                                    (
                                                        WindowsShortcutPreset::Alt,
                                                        lang.pick("Alt (Mac-like)", "Alt (类 Mac)"),
                                                        "win-preset-alt",
                                                    ),
                                                ]
                                                .into_iter()
                                                .map(|(preset, lbl, id)| {
                                                    let active = cur_preset == preset;
                                                    div()
                                                        .id(id)
                                                        .px(px(9.0))
                                                        .py(px(4.0))
                                                        .rounded(px(6.0))
                                                        .when(active, |el| {
                                                            el.bg(rgb(t.pane_bg))
                                                                .border_1()
                                                                .border_color(rgb(t.border_subtle))
                                                                .shadow_xs()
                                                        })
                                                        .when(!active, |el| {
                                                            el.hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                                        })
                                                        .cursor_pointer()
                                                        .text_size(px(11.0))
                                                        .font_weight(if active {
                                                            FontWeight::SEMIBOLD
                                                        } else {
                                                            FontWeight::NORMAL
                                                        })
                                                        .text_color(rgb(if active {
                                                            t.text
                                                        } else {
                                                            t.text_dim
                                                        }))
                                                        .on_click(cx.listener(move |this, _, _, cx| {
                                                            if this.config.windows_shortcut_preset != preset {
                                                                this.config.windows_shortcut_preset = preset;
                                                                for term in this.terminals.values() {
                                                                    term.update(cx, |tv, _| {
                                                                        tv.windows_shortcut_preset = preset;
                                                                    });
                                                                }
                                                                let mut disk = AppConfig::load();
                                                                disk.windows_shortcut_preset = preset;
                                                                let _ = disk.save();
                                                                cx.notify();
                                                            }
                                                        }))
                                                        .child(lbl)
                                                }),
                                            ),
                                    )
                                })
                            })
                            .children(categories.into_iter().map(|cat| {
                                let cat_label = match cat {
                                    "Tabs & Panes" => lang.pick("Tabs & Panes", "标签页与窗格"),
                                    "Sessions & Hosts" => lang.pick("Sessions & Hosts", "会话与主机"),
                                    _ => lang.pick("View & App", "视图与应用"),
                                };
                                let actions: Vec<AppAction> = AppAction::ALL
                                    .iter()
                                    .copied()
                                    .filter(|a| a.category() == cat)
                                    .collect();
                                div()
                                    .w_full()
                                    .flex()
                                    .flex_col()
                                    .gap(px(4.0))
                                    .child(
                                        div()
                                            .px(px(4.0))
                                            .pb(px(2.0))
                                            .text_size(px(11.0))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(t.text_dim))
                                            .child(cat_label),
                                    )
                                    .children(actions.into_iter().map(|action| {
                                        let shortcuts = self.config.shortcuts_for(action);
                                        let is_rec_add = recording == Some((action, None));
                                        let has_any = !shortcuts.is_empty();
                                        let row_group = SharedString::from(format!("sc-set-row-{}", action.id()));
                                        div()
                                            .id(SharedString::from(format!("sc-set-{}", action.id())))
                                            .group(row_group.clone())
                                            .w_full()
                                            .px(px(10.0))
                                            .py(px(7.0))
                                            .rounded(px(9.0))
                                            .bg(rgb(t.pane_bg))
                                            .border_1()
                                            .border_color(rgb(t.border_subtle))
                                            .flex()
                                            .items_center()
                                            .justify_between()
                                            .gap(px(8.0))
                                            .child(
                                                div()
                                                    .text_size(px(12.5))
                                                    .text_color(rgb(t.text))
                                                    .child(lang.action_title(action)),
                                            )
                                            .child(
                                                div()
                                                    .flex()
                                                    .flex_wrap()
                                                    .items_center()
                                                    .justify_end()
                                                    .gap(px(5.0))
                                                    .children(shortcuts.into_iter().enumerate().map(|(sidx, sc)| {
                                                        let is_rec_slot = recording == Some((action, Some(sidx)));
                                                        let caps = sc.display_caps();
                                                        div()
                                                            .id(SharedString::from(format!("sc-set-cap-{}-{sidx}", action.id())))
                                                            .flex()
                                                            .items_center()
                                                            .gap(px(2.0))
                                                            .px(px(6.0))
                                                            .py(px(2.5))
                                                            .rounded(px(6.0))
                                                            .bg(rgb(if is_rec_slot { t.accent } else { t.sidebar_hover }))
                                                            .border_1()
                                                            .border_color(rgb(if is_rec_slot { t.accent } else { t.border_subtle }))
                                                            .cursor_pointer()
                                                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                                cx.stop_propagation();
                                                                this.shortcut_conflict = None;
                                                                this.recording_shortcut = Some((action, Some(sidx)));
                                                                cx.notify();
                                                            }))
                                                            .when(is_rec_slot, |el| {
                                                                el.child(
                                                                    div()
                                                                        .text_size(px(10.5))
                                                                        .font_weight(FontWeight::MEDIUM)
                                                                        .text_color(rgb(0xFFFFFF))
                                                                        .child(lang.pick("Press keys…", "请按键…")),
                                                                )
                                                            })
                                                            .when(!is_rec_slot, |el| {
                                                                el.children(caps.into_iter().map(|c| {
                                                                    div()
                                                                        .text_size(px(11.0))
                                                                        .font_weight(FontWeight::MEDIUM)
                                                                        .text_color(rgb(t.text))
                                                                        .child(c)
                                                                }))
                                                                .child(
                                                                    div()
                                                                        .id(SharedString::from(format!("sc-set-del-{}-{sidx}", action.id())))
                                                                        .ml(px(3.0))
                                                                        .w(px(14.0))
                                                                        .h(px(14.0))
                                                                        .rounded(px(4.0))
                                                                        .flex()
                                                                        .items_center()
                                                                        .justify_center()
                                                                        .hover(move |s| s.bg(rgb(t.sidebar_active)))
                                                                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                                                        .on_click(cx.listener(move |this, _, _, cx| {
                                                                            cx.stop_propagation();
                                                                            this.config.remove_shortcut_at(action, sidx);
                                                                            let _ = this.config.save();
                                                                            cx.notify();
                                                                        }))
                                                                        .child(icon_close(t.text_faint, 9.5)),
                                                                )
                                                            })
                                                    }))
                                                    .child(if is_rec_add {
                                                        div()
                                                            .px(px(7.0))
                                                            .py(px(2.5))
                                                            .rounded(px(6.0))
                                                            .bg(rgb(t.accent))
                                                            .text_size(px(10.5))
                                                            .font_weight(FontWeight::MEDIUM)
                                                            .text_color(rgb(0xFFFFFF))
                                                            .child(lang.pick("Press keys…", "请按键…"))
                                                            .into_any_element()
                                                    } else {
                                                        div()
                                                            .id(SharedString::from(format!("sc-set-add-{}", action.id())))
                                                            .px(px(6.0))
                                                            .py(px(2.5))
                                                            .rounded(px(6.0))
                                                            .bg(rgb(t.sidebar_hover))
                                                            .border_1()
                                                            .border_color(rgb(t.border_subtle))
                                                            .cursor_pointer()
                                                            .flex()
                                                            .items_center()
                                                            .gap(px(3.0))
                                                            .when(has_any, |el| {
                                                                el.opacity(0.0)
                                                                    .group_hover(row_group.clone(), |s| s.opacity(1.0))
                                                            })
                                                            .hover(move |s| s.border_color(rgb(t.accent)))
                                                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                                cx.stop_propagation();
                                                                this.shortcut_conflict = None;
                                                                this.recording_shortcut = Some((action, None));
                                                                cx.notify();
                                                            }))
                                                            .child(icon_plus(t.text_dim, 10.5))
                                                            .when(!has_any, |el| {
                                                                el.child(
                                                                    div()
                                                                        .text_size(px(10.5))
                                                                        .text_color(rgb(t.text_faint))
                                                                        .child(lang.pick("Add", "添加")),
                                                                )
                                                            })
                                                            .into_any_element()
                                                    }),
                                            )
                                    }))
                            })),
                    )
                    .into_any_element()
            }
            SettingsTab::Hosts => {
                let snaps = self.snapshots.clone();
                let host_count = snaps.len();
                let editing_id = self.editing_host_id.clone();
                let popup_open = self.add_host_popup.is_some();
                let copied_err_id = self.copied_host_error_id.clone();
                let mono_font = self.config.font_family.clone();

                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .h_full()
                    .min_h(px(0.0))
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    // Fixed top Hosts header with "+ Add ▾" popup trigger
                    .child(
                        div()
                            .flex_shrink_0()
                            .w_full()
                            .min_w(px(0.0))
                            .px(px(20.0))
                            .pt(px(16.0))
                            .pb(px(11.0))
                            .border_b_1()
                            .border_color(rgb(t.border_subtle))
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(7.0))
                                    .child(
                                        div()
                                            .text_size(px(13.5))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(t.text))
                                            .child(lang.pick("Hosts", "主机列表")),
                                    )
                                    .child(
                                        div()
                                            .px(px(6.0))
                                            .py(px(1.0))
                                            .rounded(px(99.0))
                                            .bg(rgb(t.sidebar_hover))
                                            .text_size(px(10.5))
                                            .text_color(rgb(t.text_dim))
                                            .child(format!("{host_count}")),
                                    ),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.0))
                                    .when_some(first_online_rex_host.clone(), |el, hid| {
                                        el.child(
                                            div()
                                                .id("hosts-sync-rex-btn")
                                                .flex_shrink_0()
                                                .h(px(28.0))
                                                .px(px(10.0))
                                                .rounded(px(8.0))
                                                .bg(rgb(t.sidebar_hover))
                                                .border_1()
                                                .border_color(rgb(t.border_subtle))
                                                .flex()
                                                .items_center()
                                                .gap(px(5.0))
                                                .text_size(px(12.0))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(rgb(t.text_dim))
                                                .cursor_pointer()
                                                .hover(move |s| s.bg(rgb(t.sidebar_active)).text_color(rgb(t.text)))
                                                .tooltip(hover_tooltip(
                                                    lang.pick("Sync Hosts from Rex", "从 Rex 同步主机"),
                                                    None,
                                                    t,
                                                ))
                                                .on_click(cx.listener(move |this, _, _, _| {
                                                    this.backend.send(HostCommand::ImportHosts {
                                                        from_host_id: hid.clone(),
                                                    });
                                                }))
                                                .child(icon_refresh(t.text_dim, 12.5))
                                                .child(lang.pick("Sync from Rex", "从 Rex 同步")),
                                        )
                                    })
                                    .child(
                                        div()
                                            .id("hosts-add-menu-btn")
                                            .flex_shrink_0()
                                            .h(px(28.0))
                                            .px(px(11.0))
                                            .rounded(px(8.0))
                                            .bg(rgb(if popup_open { t.sidebar_active } else { t.accent }))
                                            .flex()
                                            .items_center()
                                            .gap(px(5.0))
                                            .text_size(px(12.0))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(rgb(if popup_open { t.text } else { 0xFFFFFF }))
                                            .cursor_pointer()
                                            .tooltip(hover_tooltip(
                                                lang.pick(
                                                    "Add host manually or discover remotes",
                                                    "手动添加主机或发现远端主机",
                                                ),
                                                None,
                                                t,
                                            ))
                                            .on_click(cx.listener(|this, _, w, cx| {
                                                if this.add_host_popup.is_some() {
                                                    this.add_host_popup = None;
                                                    this.host_form = None;
                                                    cx.notify();
                                                } else {
                                                    this.open_add_host_popup(AddHostPopupTab::Manual, None, w, cx);
                                                }
                                            }))
                                            .child(icon_plus(
                                                if popup_open { t.text } else { 0xFFFFFF },
                                                13.0,
                                            ))
                                            .child(lang.pick("Add ▾", "添加 ▾")),
                                    ),
                            ),
                    )
                    // Full-height bottom-aligned Configured Hosts card with internal smooth vertical scroll
                    .child(
                        div()
                            .flex_1()
                            .w_full()
                            .min_w(px(0.0))
                            .min_h(px(0.0))
                            .p(px(14.0))
                            .flex()
                            .flex_col()
                            .overflow_hidden()
                            .child(
                                div()
                                    .size_full()
                                    .min_w(px(0.0))
                                    .min_h(px(0.0))
                                    .overflow_hidden()
                                    .rounded(px(10.0))
                                    .bg(rgb(t.pane_bg))
                                    .border_1()
                                    .border_color(rgb(t.border_subtle))
                                    .flex()
                                    .flex_col()
                                    .child(
                                        div()
                                            .id("settings-hosts-scroll")
                                            .flex_1()
                                            .w_full()
                                            .min_w(px(0.0))
                                            .min_h(px(0.0))
                                            .overflow_y_scroll()
                                            .overflow_x_hidden()
                                            .flex()
                                            .flex_col()
                                            .children(snaps.into_iter().enumerate().map(|(i, h)| {
                                let hid_drag = h.config.id.clone();
                                let hid_chk = h.config.id.clone();
                                let hid_up = h.config.id.clone();
                                let hid_dn = h.config.id.clone();
                                let hid_disc = h.config.id.clone();
                                let hid_re = h.config.id.clone();
                                let hid_rm = h.config.id.clone();
                                let hid_err_copy = h.config.id.clone();
                                let cfg_edit = h.config.clone();
                                let is_editing = editing_id.as_deref() == Some(h.config.id.as_str());
                                let is_hc = h.config.backend == HostBackend::HerdrCore;
                                let is_online = h.status == ConnStatus::Online;
                                let can_up = i > 0;
                                let can_dn = i + 1 < host_count;
                                let dot_color = match h.status {
                                    ConnStatus::Online => t.online,
                                    ConnStatus::Connecting => t.text_faint,
                                    ConnStatus::Offline => t.blocked,
                                };
                                let jump_hops = h.config.effective_jump_hops();
                                let jump_summary = if jump_hops.is_empty() {
                                    None
                                } else {
                                    Some(
                                        jump_hops
                                            .iter()
                                            .map(|hp| hp.host.as_str())
                                            .collect::<Vec<_>>()
                                            .join(" → "),
                                    )
                                };
                                let has_any_pw = h.config.has_any_ssh_password();
                                let host_err = h.error.filter(|_| h.status != ConnStatus::Online);
                                let err_copied = copied_err_id.as_deref() == Some(h.config.id.as_str());
                                let mono_err = mono_font.clone();
                                let drag_payload = DragHost {
                                    host_id: hid_drag.clone(),
                                    label: h.config.label.clone(),
                                };
                                let subtitle_drag = lang.pick("Drop onto another host to reorder", "拖放到其他主机以调整顺序");

                                div()
                                    .flex_shrink_0()
                                    .w_full()
                                    .min_w(px(0.0))
                                    .when(i > 0, |el| el.border_t_1().border_color(rgb(t.border_subtle)))
                                    .flex()
                                    .flex_col()
                                    .child(
                                        div()
                                            .id(SharedString::from(format!("host-row-{hid_drag}")))
                                            .w_full()
                                            .min_w(px(0.0))
                                            .px(px(12.0))
                                            .py(px(9.0))
                                            .when(is_editing, |el| el.bg(rgba(t.accent_soft)))
                                            .flex()
                                            .items_center()
                                            .gap(px(8.0))
                                            .cursor_grab()
                                            .on_drag(drag_payload, move |drag, _, _, cx| {
                                                cx.new(|_| DragGhostView {
                                                    title: drag.label.clone().into(),
                                                    subtitle: subtitle_drag.into(),
                                                    program: None,
                                                    theme: t,
                                                })
                                            })
                                            .drag_over::<DragHost>(move |style, drag, _, _| {
                                                if drag.host_id != hid_chk {
                                                    style.border_t_2().border_color(rgb(t.accent))
                                                } else {
                                                    style
                                                }
                                            })
                                            .on_drop(cx.listener(move |this, drag: &DragHost, _, _| {
                                                if drag.host_id != hid_drag {
                                                    this.backend.send(HostCommand::MoveHost {
                                                        host_id: drag.host_id.clone(),
                                                        to_index: i,
                                                    });
                                                }
                                            }))
                                            .child(div().w(px(7.0)).h(px(7.0)).flex_shrink_0().rounded(px(99.0)).bg(rgb(dot_color)))
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w(px(0.0))
                                                    .overflow_hidden()
                                                    .flex()
                                                    .flex_col()
                                                    .child(
                                                        div()
                                                            .w_full()
                                                            .min_w(px(0.0))
                                                            .flex()
                                                            .items_center()
                                                            .gap(px(6.0))
                                                            .child(
                                                                div()
                                                                    .text_size(px(12.5))
                                                                    .font_weight(FontWeight::MEDIUM)
                                                                    .text_color(rgb(t.text))
                                                                    .truncate()
                                                                    .child(h.config.label.clone()),
                                                            )
                                                            .child(
                                                                div()
                                                                    .flex_shrink_0()
                                                                    .px(px(5.0))
                                                                    .py(px(1.0))
                                                                    .rounded(px(4.0))
                                                                    .bg(rgb(t.sidebar_hover))
                                                                    .text_size(px(9.5))
                                                                    .text_color(rgb(if is_hc { t.accent } else { t.text_faint }))
                                                                    .child(if is_hc { "herdr-core" } else { "rex" }),
                                                            )
                                                            .when_some(jump_summary, |el, j| {
                                                                el.child(
                                                                    div()
                                                                        .flex_shrink_0()
                                                                        .max_w(px(150.0))
                                                                        .px(px(5.0))
                                                                        .py(px(1.0))
                                                                        .rounded(px(4.0))
                                                                        .bg(rgba(t.accent_soft))
                                                                        .text_size(px(9.5))
                                                                        .text_color(rgb(t.accent))
                                                                        .truncate()
                                                                        .child(format!("via {j}")),
                                                                )
                                                            })
                                                            .when(has_any_pw, |el| {
                                                                el.child(
                                                                    div()
                                                                        .flex_shrink_0()
                                                                        .px(px(5.0))
                                                                        .py(px(1.0))
                                                                        .rounded(px(4.0))
                                                                        .bg(rgb(t.sidebar_hover))
                                                                        .text_size(px(9.5))
                                                                        .text_color(rgb(t.text_dim))
                                                                        .child(lang.pick("password", "密码")),
                                                                )
                                                            }),
                                                    )
                                                    .child(
                                                        div()
                                                            .w_full()
                                                            .text_size(px(11.0))
                                                            .text_color(rgb(t.text_dim))
                                                            .truncate()
                                                            .child(h.config.url.clone()),
                                                    ),
                                            )
                                            // Reorder up/down + Edit + Discover + Reconnect + Delete (uniform SVG icons + tooltips)
                                            .child(
                                                div()
                                                    .flex_shrink_0()
                                                    .flex()
                                                    .items_center()
                                                    .gap(px(2.0))
                                                    .child(
                                                        div()
                                                            .id(SharedString::from(format!("host-up-{hid_up}")))
                                                            .w(px(22.0))
                                                            .h(px(22.0))
                                                            .rounded(px(6.0))
                                                            .flex()
                                                            .items_center()
                                                            .justify_center()
                                                            .tooltip(hover_tooltip(lang.pick("Move Up", "上移"), None, t))
                                                            .when(can_up, |el| {
                                                                el.cursor_pointer()
                                                                    .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                                                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                                                    .on_click(cx.listener(move |this, _, _, _| {
                                                                        this.backend.send(HostCommand::MoveHost {
                                                                            host_id: hid_up.clone(),
                                                                            to_index: i.saturating_sub(1),
                                                                        });
                                                                    }))
                                                            })
                                                            .when(!can_up, |el| el.opacity(0.28))
                                                            .child(icon_arrow_up(t.text_dim, 13.0)),
                                                    )
                                                    .child(
                                                        div()
                                                            .id(SharedString::from(format!("host-dn-{hid_dn}")))
                                                            .w(px(22.0))
                                                            .h(px(22.0))
                                                            .rounded(px(6.0))
                                                            .flex()
                                                            .items_center()
                                                            .justify_center()
                                                            .tooltip(hover_tooltip(lang.pick("Move Down", "下移"), None, t))
                                                            .when(can_dn, |el| {
                                                                el.cursor_pointer()
                                                                    .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                                                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                                                    .on_click(cx.listener(move |this, _, _, _| {
                                                                        this.backend.send(HostCommand::MoveHost {
                                                                            host_id: hid_dn.clone(),
                                                                            to_index: i + 1,
                                                                        });
                                                                    }))
                                                            })
                                                            .when(!can_dn, |el| el.opacity(0.28))
                                                            .child(icon_arrow_down(t.text_dim, 13.0)),
                                                    )
                                                    .child(
                                                        div()
                                                            .id(SharedString::from(format!("host-edit-{}", cfg_edit.id)))
                                                            .w(px(24.0))
                                                            .h(px(24.0))
                                                            .rounded(px(6.0))
                                                            .flex()
                                                            .items_center()
                                                            .justify_center()
                                                            .when(is_editing, |el| el.bg(rgb(t.sidebar_active)))
                                                            .cursor_pointer()
                                                            .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                                            .tooltip(hover_tooltip(
                                                                lang.pick("Edit Host", "编辑主机"),
                                                                None,
                                                                t,
                                                            ))
                                                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                                            .on_click(cx.listener(move |this, _, w, cx| {
                                                                if this.editing_host_id.as_deref() == Some(cfg_edit.id.as_str()) {
                                                                    this.editing_host_id = None;
                                                                    this.host_form = None;
                                                                    this.add_host_error = None;
                                                                    cx.notify();
                                                                } else {
                                                                    this.start_edit_host(&cfg_edit, w, cx);
                                                                }
                                                            }))
                                                            .child(icon_edit(if is_editing { t.accent } else { t.text_dim }, 13.0)),
                                                    )
                                                    .when(is_online, |el| {
                                                        el.child(
                                                            div()
                                                                .id(SharedString::from(format!("host-disc-{hid_disc}")))
                                                                .w(px(24.0))
                                                                .h(px(24.0))
                                                                .rounded(px(6.0))
                                                                .flex()
                                                                .items_center()
                                                                .justify_center()
                                                                .cursor_pointer()
                                                                .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                                                .tooltip(hover_tooltip(
                                                                    lang.pick("Discover Remotes from This Host", "从此主机发现更多远端"),
                                                                    None,
                                                                    t,
                                                                ))
                                                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                                                .on_click(cx.listener(move |this, _, w, cx| {
                                                                    this.open_add_host_popup(
                                                                        AddHostPopupTab::Discover,
                                                                        Some(hid_disc.clone()),
                                                                        w,
                                                                        cx,
                                                                    );
                                                                }))
                                                                .child(icon_search(t.text_dim, 13.0)),
                                                        )
                                                    })
                                                    .child(
                                                        div()
                                                            .id(SharedString::from(format!("host-recon-{hid_re}")))
                                                            .w(px(24.0))
                                                            .h(px(24.0))
                                                            .rounded(px(6.0))
                                                            .flex()
                                                            .items_center()
                                                            .justify_center()
                                                            .cursor_pointer()
                                                            .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                                            .tooltip(hover_tooltip(
                                                                lang.pick("Reconnect", "重新连接"),
                                                                None,
                                                                t,
                                                            ))
                                                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                                            .on_click(cx.listener(move |this, _, _, _| {
                                                                this.backend.send(HostCommand::Reconnect {
                                                                    host_id: hid_re.clone(),
                                                                });
                                                            }))
                                                            .child(icon_refresh(t.text_dim, 13.0)),
                                                    )
                                                    .child(
                                                        div()
                                                            .id(SharedString::from(format!("host-del-{hid_rm}")))
                                                            .w(px(24.0))
                                                            .h(px(24.0))
                                                            .rounded(px(6.0))
                                                            .flex()
                                                            .items_center()
                                                            .justify_center()
                                                            .cursor_pointer()
                                                            .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                                            .tooltip(hover_tooltip(
                                                                lang.pick("Delete Host", "删除主机"),
                                                                None,
                                                                t,
                                                            ))
                                                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                                if this.editing_host_id.as_deref() == Some(hid_rm.as_str()) {
                                                                    this.editing_host_id = None;
                                                                    this.host_form = None;
                                                                }
                                                                if this.snapshots.iter().any(|h| {
                                                                    h.config.id == hid_rm && h.config.is_local_herdr_core()
                                                                }) {
                                                                    this.config.dismissed_local_herdr_core = true;
                                                                }
                                                                this.backend.send(HostCommand::RemoveHost {
                                                                    host_id: hid_rm.clone(),
                                                                });
                                                                cx.notify();
                                                            }))
                                                            .child(icon_close(t.text_dim, 13.0)),
                                                    ),
                                            ),
                                    )
                                    // Full multi-line scrollable SSH / connection error log box
                                    .when_some(host_err, |el, err| {
                                        let err_for_copy = err.clone();
                                        let lines: Vec<String> = err
                                            .lines()
                                            .map(|l| l.to_string())
                                            .collect();
                                        let err_bg = rgba((t.error << 8) | if t.dark { 0x1A } else { 0x12 });
                                        let err_border = rgba((t.error << 8) | if t.dark { 0x4A } else { 0x3D });
                                        el.child(
                                            div()
                                                .w_full()
                                                .min_w(px(0.0))
                                                .px(px(12.0))
                                                .pb(px(9.0))
                                                .child(
                                                    div()
                                                        .w_full()
                                                        .min_w(px(0.0))
                                                        .rounded(px(7.0))
                                                        .bg(err_bg)
                                                        .border_1()
                                                        .border_color(err_border)
                                                        .overflow_hidden()
                                                        .flex()
                                                        .flex_col()
                                                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                                        .child(
                                                            div()
                                                                .w_full()
                                                                .px(px(8.0))
                                                                .py(px(4.0))
                                                                .border_b_1()
                                                                .border_color(err_border)
                                                                .flex()
                                                                .items_center()
                                                                .justify_between()
                                                                .gap(px(6.0))
                                                                .child(
                                                                    div()
                                                                        .text_size(px(10.0))
                                                                        .font_weight(FontWeight::SEMIBOLD)
                                                                        .text_color(rgb(t.error))
                                                                        .child(lang.pick("Connection Log", "连接错误日志")),
                                                                )
                                                                .child(
                                                                    div()
                                                                        .id(SharedString::from(format!("host-err-copy-{hid_err_copy}")))
                                                                        .px(px(6.0))
                                                                        .py(px(1.5))
                                                                        .rounded(px(4.0))
                                                                        .bg(rgb(t.pane_bg))
                                                                        .border_1()
                                                                        .border_color(err_border)
                                                                        .text_size(px(10.0))
                                                                        .text_color(rgb(if err_copied { t.online } else { t.text_dim }))
                                                                        .cursor_pointer()
                                                                        .hover(move |s| s.text_color(rgb(t.text)))
                                                                        .on_click(cx.listener(move |this, _, _, cx| {
                                                                            cx.write_to_clipboard(ClipboardItem::new_string(err_for_copy.clone()));
                                                                            this.copied_host_error_id = Some(hid_err_copy.clone());
                                                                            cx.notify();
                                                                            let expected = hid_err_copy.clone();
                                                                            cx.spawn(async move |weak, cx| {
                                                                                cx.background_executor().timer(Duration::from_secs(2)).await;
                                                                                let _ = weak.update(cx, |this, cx| {
                                                                                    if this.copied_host_error_id.as_deref() == Some(expected.as_str()) {
                                                                                        this.copied_host_error_id = None;
                                                                                        cx.notify();
                                                                                    }
                                                                                });
                                                                            })
                                                                            .detach();
                                                                        }))
                                                                        .child(if err_copied {
                                                                            lang.pick("Copied ✓", "已复制 ✓")
                                                                        } else {
                                                                            lang.pick("Copy Log", "复制日志")
                                                                        }),
                                                                ),
                                                        )
                                                        .child(
                                                            div()
                                                                .id(SharedString::from(format!("host-err-log-{i}")))
                                                                .w_full()
                                                                .max_h(px(116.0))
                                                                .overflow_y_scroll()
                                                                .px(px(8.0))
                                                                .py(px(6.0))
                                                                .flex()
                                                                .flex_col()
                                                                .gap(px(2.0))
                                                                .font_family(mono_err)
                                                                .text_size(px(10.5))
                                                                .line_height(px(14.5))
                                                                .text_color(rgb(t.error))
                                                                .children(lines.into_iter().map(|line| {
                                                                    div().w_full().min_w(px(0.0)).child(line)
                                                                })),
                                                        ),
                                                ),
                                        )
                                    })
                                    // Inline Edit Host panel when editing this host
                                    .when(is_editing, |el| {
                                        el.child(
                                            div()
                                                .w_full()
                                                .min_w(px(0.0))
                                                .px(px(12.0))
                                                .py(px(10.0))
                                                .bg(rgb(t.sidebar_bg))
                                                .border_t_1()
                                                .border_color(rgb(t.border_subtle))
                                                .child(self.render_host_form_fields(true, cx)),
                                        )
                                    })
                            })),
                                    ),
                            ),
                    )
                    .into_any_element()
            }
        };

        div()
            .id("settings-backdrop")
            .occlude()
            .absolute()
            .inset_0()
            .bg(rgba(0x00000077))
            .flex()
            .items_center()
            .justify_center()
            .track_focus(&self.modal_focus)
            .on_scroll(|_, _, cx| cx.stop_propagation())
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.settings_open = None;
                    this.language_dropdown_open = false;
                    this.add_host_popup = None;
                    this.editing_host_id = None;
                    this.host_form = None;
                    this.add_host_error = None;
                    cx.notify();
                }),
            )
            .child(
                div()
                    .relative()
                    .w(px(680.0))
                    .max_w(px(680.0))
                    .h(px(520.0))
                    .rounded(px(14.0))
                    .bg(rgb(t.sidebar_bg))
                    .border_1()
                    .border_color(rgb(t.border))
                    .shadow_lg()
                    .flex()
                    .flex_row()
                    .overflow_hidden()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    // Left settings navigation rail (macOS / Rex Settings style)
                    .child(
                        div()
                            .w(px(156.0))
                            .flex_shrink_0()
                            .h_full()
                            .p(px(12.0))
                            .border_r_1()
                            .border_color(rgb(t.border_subtle))
                            .flex()
                            .flex_col()
                            .gap(px(4.0))
                            .child(
                                div()
                                    .px(px(10.0))
                                    .py(px(6.0))
                                    .text_size(px(14.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(t.text))
                                    .child(lang.pick("Settings", "设置")),
                            )
                            .child(settings_nav_item(
                                "nav-general",
                                icon_settings(if tab == SettingsTab::General { t.text } else { t.text_dim }),
                                lang.pick("General", "通用"),
                                tab == SettingsTab::General,
                                t,
                                cx.listener(|this, _, _, cx| {
                                    this.settings_open = Some(SettingsTab::General);
                                    this.language_dropdown_open = false;
                                    this.add_host_popup = None;
                                    this.editing_host_id = None;
                                    this.recording_shortcut = None;
                                    this.shortcut_conflict = None;
                                    cx.notify();
                                }),
                            ))
                            .child(settings_nav_item(
                                "nav-appearance",
                                icon_sun(if tab == SettingsTab::Appearance { t.text } else { t.text_dim }),
                                lang.pick("Appearance", "外观"),
                                tab == SettingsTab::Appearance,
                                t,
                                cx.listener(|this, _, _, cx| {
                                    this.settings_open = Some(SettingsTab::Appearance);
                                    this.language_dropdown_open = false;
                                    this.add_host_popup = None;
                                    this.editing_host_id = None;
                                    this.recording_shortcut = None;
                                    this.shortcut_conflict = None;
                                    cx.notify();
                                }),
                            ))
                            .child(settings_nav_item(
                                "nav-shortcuts",
                                icon_command(if tab == SettingsTab::Shortcuts { t.text } else { t.text_dim }),
                                lang.pick("Shortcuts", "快捷键"),
                                tab == SettingsTab::Shortcuts,
                                t,
                                cx.listener(|this, _, _, cx| {
                                    this.settings_open = Some(SettingsTab::Shortcuts);
                                    this.language_dropdown_open = false;
                                    this.add_host_popup = None;
                                    this.editing_host_id = None;
                                    this.recording_shortcut = None;
                                    this.shortcut_conflict = None;
                                    cx.notify();
                                }),
                            ))
                            .child(settings_nav_item(
                                "nav-hosts",
                                icon_globe(if tab == SettingsTab::Hosts { t.text } else { t.text_dim }, 14.5),
                                lang.pick("Hosts", "主机"),
                                tab == SettingsTab::Hosts,
                                t,
                                cx.listener(|this, _, _, cx| {
                                    this.settings_open = Some(SettingsTab::Hosts);
                                    this.language_dropdown_open = false;
                                    this.add_host_popup = None;
                                    this.recording_shortcut = None;
                                    this.shortcut_conflict = None;
                                    cx.notify();
                                }),
                            ))
                            .child(div().flex_1())
                            .child(
                                div()
                                    .id("settings-close")
                                    .px(px(10.0))
                                    .py(px(6.0))
                                    .rounded(px(8.0))
                                    .text_size(px(12.0))
                                    .text_color(rgb(t.text_dim))
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(rgb(t.sidebar_hover)).text_color(rgb(t.text)))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.settings_open = None;
                                        this.add_host_popup = None;
                                        this.editing_host_id = None;
                                        this.host_form = None;
                                        cx.notify();
                                    }))
                                    .child(lang.pick("Done", "完成")),
                            ),
                    )
                    // Right settings body
                    .child(content)
                    // Floating "+ Add ▾" popup menu (Manual Add + Discover Remotes + Quick Actions)
                    .when_some(self.add_host_popup, |el, popup_tab| {
                        el.child(self.render_add_host_popup(
                            popup_tab,
                            show_add_local_herdr,
                            first_online_rex_host,
                            cx,
                        ))
                    }),
            )
    }

    /// Reusable host editor form (used both for inline Edit Host and inside the "+ Add ▾" popup),
    /// backed by full cursor/selection/IME `TextInputView` fields and line-by-line multi-hop jump rows.
    fn render_host_form_fields(&self, is_edit: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.theme;
        let lang = self.lang();
        let add_backend = self.add_host_backend;
        let Some(ref form) = self.host_form else {
            return div().into_any_element();
        };
        let label_inp = form.label.clone();
        let addr_inp = form.address.clone();
        let pw_inp = form.password.clone();
        let hops: Vec<(usize, u64, Entity<TextInputView>, Entity<TextInputView>)> = form
            .hops
            .iter()
            .enumerate()
            .map(|(idx, r)| (idx, r.id, r.host.clone(), r.password.clone()))
            .collect();

        div()
            .w_full()
            .min_w(px(0.0))
            .flex()
            .flex_col()
            .gap(px(8.0))
            // Backend protocol toggle
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        div()
                            .text_size(px(11.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(t.text_dim))
                            .child(lang.pick("Backend", "后端类型")),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(3.0))
                            .p(px(2.0))
                            .rounded(px(8.0))
                            .bg(rgb(t.pane_bg))
                            .border_1()
                            .border_color(rgb(t.border_subtle))
                            .children(
                                [
                                    (HostBackend::Rex, "Rex"),
                                    (HostBackend::HerdrCore, "herdr-core"),
                                ]
                                .into_iter()
                                .map(|(bk, lbl)| {
                                    let active = add_backend == bk;
                                    div()
                                        .id(SharedString::from(format!("form-bk-{is_edit}-{lbl}")))
                                        .px(px(9.0))
                                        .py(px(3.0))
                                        .rounded(px(6.0))
                                        .bg(rgb(if active { t.sidebar_active } else { t.pane_bg }))
                                        .text_size(px(11.0))
                                        .font_weight(if active { FontWeight::SEMIBOLD } else { FontWeight::NORMAL })
                                        .text_color(rgb(if active { t.text } else { t.text_dim }))
                                        .cursor_pointer()
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.add_host_backend = bk;
                                            this.add_host_error = None;
                                            if let Some(ref f) = this.host_form {
                                                let lang = this.lang();
                                                let ph: SharedString = if bk == HostBackend::HerdrCore {
                                                    lang.pick("ssh://user@host, alias, or local://", "ssh://user@host、SSH 别名或 local://").into()
                                                } else {
                                                    lang.pick("ssh://user@host, Tailscale, HTTP, or local://", "ssh://user@host、Tailscale、HTTP 或 local://").into()
                                                };
                                                f.address.update(cx, |inp, cx| {
                                                    inp.placeholder = ph;
                                                    cx.notify();
                                                });
                                            }
                                            cx.notify();
                                        }))
                                        .child(lbl)
                                }),
                            ),
                    ),
            )
            // Name / Label input
            .child(label_inp)
            // Address / URL input
            .child(addr_inp)
            // Target SSH Password input
            .child(pw_inp)
            // Line-by-line Multi-hop SSH Jump section (with optional per-hop password)
            .child(
                div()
                    .w_full()
                    .min_w(px(0.0))
                    .p(px(8.0))
                    .rounded(px(8.0))
                    .bg(rgba((t.sidebar_hover << 8) | if t.dark { 0x45 } else { 0x55 }))
                    .border_1()
                    .border_color(rgb(t.border_subtle))
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(t.text_dim))
                                    .child(lang.pick(
                                        "SSH Jump Hops (multi-hop)",
                                        "SSH 跳板机（支持多级与逐级密码）",
                                    )),
                            )
                            .child(
                                div()
                                    .id(SharedString::from(format!("form-add-hop-{is_edit}")))
                                    .px(px(8.0))
                                    .py(px(2.5))
                                    .rounded(px(6.0))
                                    .bg(rgb(t.pane_bg))
                                    .border_1()
                                    .border_color(rgb(t.border))
                                    .text_size(px(10.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(t.accent))
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                    .on_click(cx.listener(|this, _, w, cx| {
                                        this.add_jump_hop_row(w, cx);
                                    }))
                                    .child(lang.pick("+ Add Hop", "+ 添加跳板")),
                            ),
                    )
                    .when(hops.is_empty(), |el| {
                        el.child(
                            div()
                                .text_size(px(10.5))
                                .text_color(rgb(t.text_faint))
                                .child(lang.pick(
                                    "Direct connection — click \"+ Add Hop\" to chain bastion hosts",
                                    "直连目标主机 — 点击「+ 添加跳板」按顺序添加一级或多级跳板机",
                                )),
                        )
                    })
                    .children(hops.into_iter().map(|(idx, row_id, host_inp, pw_inp)| {
                        div()
                            .w_full()
                            .min_w(px(0.0))
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .w(px(18.0))
                                    .h(px(18.0))
                                    .flex_shrink_0()
                                    .rounded(px(99.0))
                                    .bg(rgba(t.accent_soft))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_size(px(10.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(t.accent))
                                    .child(format!("{}", idx + 1)),
                            )
                            .child(div().flex_1().min_w(px(0.0)).child(host_inp))
                            .child(div().w(px(148.0)).flex_shrink_0().child(pw_inp))
                            .child(
                                div()
                                    .id(SharedString::from(format!("hop-rm-{is_edit}-{row_id}")))
                                    .w(px(24.0))
                                    .h(px(24.0))
                                    .flex_shrink_0()
                                    .rounded(px(6.0))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                    .tooltip(hover_tooltip(lang.pick("Remove Hop", "移除跳板"), None, t))
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.remove_jump_hop_row(row_id, cx);
                                    }))
                                    .child(icon_close(t.text_dim, 12.0)),
                            )
                    })),
            )
            .when_some(self.add_host_error.clone(), |el, err| {
                el.child(div().w_full().text_size(px(11.0)).text_color(rgb(t.error)).child(err))
            })
            // Cancel & Save / Add buttons
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap(px(6.0))
                    .child(
                        div()
                            .id(SharedString::from(format!("form-cancel-{is_edit}")))
                            .h(px(28.0))
                            .px(px(11.0))
                            .rounded(px(7.0))
                            .bg(rgb(t.sidebar_hover))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(11.5))
                            .text_color(rgb(t.text_dim))
                            .cursor_pointer()
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.cancel_host_form(cx);
                            }))
                            .child(lang.pick("Cancel", "取消")),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("form-submit-{is_edit}")))
                            .h(px(28.0))
                            .px(px(14.0))
                            .rounded(px(7.0))
                            .bg(rgb(t.accent))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(11.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(0xFFFFFF))
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _, _, cx| this.submit_add_host(cx)))
                            .child(if is_edit {
                                lang.pick("Save", "保存")
                            } else {
                                lang.pick("Add Host", "添加主机")
                            }),
                    ),
            )
            .into_any_element()
    }

    /// Floating "+ Add ▾" popup menu inside Settings -> Hosts (Manual Add + Quick Actions + Discover Remotes).
    fn render_add_host_popup(
        &self,
        popup_tab: AddHostPopupTab,
        show_add_local_herdr: bool,
        first_online_rex_host: Option<String>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let t = self.theme;
        let lang = self.lang();
        let snaps = self.snapshots.clone();
        let discovered = self.backend.discovered_remotes();
        let discovering = self.backend.is_discovering();

        div()
            .id("add-host-popup-backdrop")
            .occlude()
            .absolute()
            .inset_0()
            .bg(rgba(0x00000044))
            .on_scroll(|_, _, cx| cx.stop_propagation())
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.add_host_popup = None;
                    this.host_form = None;
                    this.add_host_error = None;
                    cx.notify();
                }),
            )
            .child(
                div()
                    .absolute()
                    .top(px(46.0))
                    .right(px(18.0))
                    .w(px(476.0))
                    .max_h(px(456.0))
                    .rounded(px(12.0))
                    .bg(rgb(t.sidebar_bg))
                    .border_1()
                    .border_color(rgb(t.border))
                    .shadow_lg()
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    // Popup header tabs: Manual Add | Discover Remotes
                    .child(
                        div()
                            .flex_shrink_0()
                            .px(px(12.0))
                            .py(px(10.0))
                            .border_b_1()
                            .border_color(rgb(t.border_subtle))
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(4.0))
                                    .p(px(2.0))
                                    .rounded(px(8.0))
                                    .bg(rgb(t.pane_bg))
                                    .border_1()
                                    .border_color(rgb(t.border_subtle))
                                    .child(
                                        div()
                                            .id("popup-tab-manual")
                                            .px(px(10.0))
                                            .py(px(4.0))
                                            .rounded(px(6.0))
                                            .bg(rgb(if popup_tab == AddHostPopupTab::Manual {
                                                t.sidebar_active
                                            } else {
                                                t.pane_bg
                                            }))
                                            .text_size(px(11.5))
                                            .font_weight(if popup_tab == AddHostPopupTab::Manual {
                                                FontWeight::SEMIBOLD
                                            } else {
                                                FontWeight::NORMAL
                                            })
                                            .text_color(rgb(if popup_tab == AddHostPopupTab::Manual {
                                                t.text
                                            } else {
                                                t.text_dim
                                            }))
                                            .cursor_pointer()
                                            .on_click(cx.listener(|this, _, w, cx| {
                                                this.open_add_host_popup(AddHostPopupTab::Manual, None, w, cx);
                                            }))
                                            .child(lang.pick("Manual Add", "手动添加")),
                                    )
                                    .child(
                                        div()
                                            .id("popup-tab-discover")
                                            .px(px(10.0))
                                            .py(px(4.0))
                                            .rounded(px(6.0))
                                            .bg(rgb(if popup_tab == AddHostPopupTab::Discover {
                                                t.sidebar_active
                                            } else {
                                                t.pane_bg
                                            }))
                                            .text_size(px(11.5))
                                            .font_weight(if popup_tab == AddHostPopupTab::Discover {
                                                FontWeight::SEMIBOLD
                                            } else {
                                                FontWeight::NORMAL
                                            })
                                            .text_color(rgb(if popup_tab == AddHostPopupTab::Discover {
                                                t.text
                                            } else {
                                                t.text_dim
                                            }))
                                            .cursor_pointer()
                                            .on_click(cx.listener(|this, _, w, cx| {
                                                this.open_add_host_popup(AddHostPopupTab::Discover, None, w, cx);
                                            }))
                                            .child(lang.pick("Discover Remotes", "发现远端")),
                                    ),
                            )
                            .child(
                                div()
                                    .id("popup-close")
                                    .w(px(24.0))
                                    .h(px(24.0))
                                    .rounded(px(6.0))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                    .tooltip(hover_tooltip(lang.pick("Close", "关闭"), Some("Esc".into()), t))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.add_host_popup = None;
                                        this.host_form = None;
                                        this.add_host_error = None;
                                        cx.notify();
                                    }))
                                    .child(icon_close(t.text_dim, 13.0)),
                            ),
                    )
                    // Popup body
                    .child(match popup_tab {
                        AddHostPopupTab::Manual => div()
                            .id("popup-manual-scroll")
                            .flex_1()
                            .min_h(px(0.0))
                            .max_h(px(400.0))
                            .overflow_y_scroll()
                            .overflow_x_hidden()
                            .p(px(14.0))
                            .flex()
                            .flex_col()
                            .gap(px(10.0))
                            // Quick add chips (Local herdr-core / Sync rex hosts)
                            .when(show_add_local_herdr || first_online_rex_host.is_some(), |el| {
                                el.child(
                                    div()
                                        .w_full()
                                        .flex()
                                        .flex_wrap()
                                        .items_center()
                                        .gap(px(6.0))
                                        .when(show_add_local_herdr, |e| {
                                            e.child(
                                                div()
                                                    .id("popup-add-local-herdr")
                                                    .px(px(9.0))
                                                    .py(px(4.5))
                                                    .rounded(px(7.0))
                                                    .bg(rgb(t.pane_bg))
                                                    .border_1()
                                                    .border_color(rgb(t.border_subtle))
                                                    .text_size(px(11.5))
                                                    .text_color(rgb(t.accent))
                                                    .cursor_pointer()
                                                    .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.config.dismissed_local_herdr_core = false;
                                                        this.backend.send(HostCommand::AddHost {
                                                            config: HostConfig::local_herdr_core(),
                                                        });
                                                        this.add_host_popup = None;
                                                        cx.notify();
                                                    }))
                                                    .child(lang.pick("+ Local herdr-core", "+ 本地 herdr-core")),
                                            )
                                        })
                                        .when_some(first_online_rex_host, |e, hid| {
                                            e.child(
                                                div()
                                                    .id("popup-sync-rex")
                                                    .px(px(9.0))
                                                    .py(px(4.5))
                                                    .rounded(px(7.0))
                                                    .bg(rgb(t.pane_bg))
                                                    .border_1()
                                                    .border_color(rgb(t.border_subtle))
                                                    .text_size(px(11.5))
                                                    .text_color(rgb(t.accent))
                                                    .cursor_pointer()
                                                    .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        this.backend.send(HostCommand::ImportHosts {
                                                            from_host_id: hid.clone(),
                                                        });
                                                        this.add_host_popup = None;
                                                        cx.notify();
                                                    }))
                                                    .child(lang.pick("Sync rex hosts", "同步 rex hosts")),
                                            )
                                        }),
                                )
                            })
                            .child(self.render_host_form_fields(false, cx))
                            .into_any_element(),
                        AddHostPopupTab::Discover => div()
                            .flex_1()
                            .min_h(px(220.0))
                            .flex()
                            .flex_col()
                            .overflow_hidden()
                            .child(
                                div()
                                    .px(px(12.0))
                                    .py(px(8.0))
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .child(
                                        div()
                                            .text_size(px(11.5))
                                            .text_color(rgb(t.text_dim))
                                            .child(if discovering {
                                                lang.pick("Scanning remote hosts & ~/.ssh/config…", "正在扫描远端主机与 ~/.ssh/config…").to_string()
                                            } else {
                                                format!(
                                                    "{} ({})",
                                                    lang.pick("Discovered Remotes", "发现的远端主机"),
                                                    discovered.len()
                                                )
                                            }),
                                    )
                                    .child(
                                        div()
                                            .id("popup-disc-refresh")
                                            .w(px(24.0))
                                            .h(px(24.0))
                                            .rounded(px(6.0))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .cursor_pointer()
                                            .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                            .tooltip(hover_tooltip(lang.pick("Rescan All", "重新扫描"), None, t))
                                            .on_click(cx.listener(|this, _, _, _| {
                                                this.backend.send(HostCommand::DiscoverRemotes {
                                                    from_host_id: None,
                                                });
                                            }))
                                            .child(icon_refresh(t.text_dim, 13.0)),
                                    ),
                            )
                            .child(
                                div()
                                    .id("popup-discover-scroll")
                                    .flex_1()
                                    .max_h(px(330.0))
                                    .overflow_y_scroll()
                                    .overflow_x_hidden()
                                    .px(px(10.0))
                                    .pb(px(10.0))
                                    .flex()
                                    .flex_col()
                                    .gap(px(4.0))
                                    .when(discovered.is_empty() && !discovering, |el| {
                                        el.child(
                                            div()
                                                .py(px(28.0))
                                                .flex()
                                                .justify_center()
                                                .text_size(px(12.0))
                                                .text_color(rgb(t.text_faint))
                                                .child(lang.pick("No remotes discovered", "未发现可添加的远端主机")),
                                        )
                                    })
                                    .children(discovered.into_iter().map(|rem| {
                                        let already_rex = snaps.iter().any(|h| {
                                            h.config.backend == HostBackend::Rex
                                                && h.config.url.eq_ignore_ascii_case(&rem.url)
                                                && h.config.jump_host == rem.jump_host
                                        });
                                        let already_hc = snaps.iter().any(|h| {
                                            h.config.backend == HostBackend::HerdrCore
                                                && h.config.url.eq_ignore_ascii_case(&rem.url)
                                                && h.config.jump_host == rem.jump_host
                                        });
                                        let already_default = if rem.backend == HostBackend::HerdrCore {
                                            already_hc
                                        } else {
                                            already_rex
                                        };
                                        let rem_rex = rem.clone();
                                        let rem_hc = rem.clone();
                                        let rem_single = rem.clone();
                                        let id_base = rem.id.clone();

                                        div()
                                            .w_full()
                                            .min_w(px(0.0))
                                            .px(px(10.0))
                                            .py(px(7.0))
                                            .rounded(px(8.0))
                                            .bg(rgb(t.pane_bg))
                                            .border_1()
                                            .border_color(rgb(t.border_subtle))
                                            .flex()
                                            .items_center()
                                            .gap(px(8.0))
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w(px(0.0))
                                                    .overflow_hidden()
                                                    .flex()
                                                    .flex_col()
                                                    .gap(px(1.5))
                                                    .child(
                                                        div()
                                                            .w_full()
                                                            .min_w(px(0.0))
                                                            .flex()
                                                            .items_center()
                                                            .gap(px(6.0))
                                                            .child(
                                                                div()
                                                                    .text_size(px(12.0))
                                                                    .font_weight(FontWeight::MEDIUM)
                                                                    .text_color(rgb(t.text))
                                                                    .truncate()
                                                                    .child(rem.label.clone()),
                                                            )
                                                            .when_some(rem.jump_host.clone(), |e, j| {
                                                                e.child(
                                                                    div()
                                                                        .flex_shrink_0()
                                                                        .max_w(px(110.0))
                                                                        .px(px(5.0))
                                                                        .py(px(0.5))
                                                                        .rounded(px(4.0))
                                                                        .bg(rgba(t.accent_soft))
                                                                        .text_size(px(9.5))
                                                                        .text_color(rgb(t.accent))
                                                                        .truncate()
                                                                        .child(format!("via {j}")),
                                                                )
                                                            }),
                                                    )
                                                    .child(
                                                        div()
                                                            .w_full()
                                                            .text_size(px(10.5))
                                                            .text_color(rgb(t.text_dim))
                                                            .truncate()
                                                            .child(format!("{} · {}", rem.url, rem.source_label)),
                                                    ),
                                            )
                                            .child(if rem.supports_both_backends {
                                                div()
                                                    .flex_shrink_0()
                                                    .flex()
                                                    .items_center()
                                                    .gap(px(4.0))
                                                    .child(
                                                        div()
                                                            .id(SharedString::from(format!("disc-rex-{id_base}")))
                                                            .px(px(7.0))
                                                            .py(px(3.0))
                                                            .rounded(px(6.0))
                                                            .bg(rgb(t.sidebar_hover))
                                                            .text_size(px(10.5))
                                                            .text_color(rgb(if already_rex { t.text_faint } else { t.text }))
                                                            .when(!already_rex, |e| {
                                                                e.cursor_pointer()
                                                                    .hover(move |s| s.bg(rgb(t.accent)).text_color(rgb(0xFFFFFF)))
                                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                                        this.add_discovered_remote(&rem_rex, Some(HostBackend::Rex), cx);
                                                                    }))
                                                            })
                                                            .child(if already_rex { "Rex ✓" } else { "+ Rex" }),
                                                    )
                                                    .child(
                                                        div()
                                                            .id(SharedString::from(format!("disc-hc-{id_base}")))
                                                            .px(px(7.0))
                                                            .py(px(3.0))
                                                            .rounded(px(6.0))
                                                            .bg(rgb(t.sidebar_hover))
                                                            .text_size(px(10.5))
                                                            .text_color(rgb(if already_hc { t.text_faint } else { t.accent }))
                                                            .when(!already_hc, |e| {
                                                                e.cursor_pointer()
                                                                    .hover(move |s| s.bg(rgb(t.accent)).text_color(rgb(0xFFFFFF)))
                                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                                        this.add_discovered_remote(&rem_hc, Some(HostBackend::HerdrCore), cx);
                                                                    }))
                                                            })
                                                            .child(if already_hc { "hc ✓" } else { "+ hc" }),
                                                    )
                                                    .into_any_element()
                                            } else {
                                                div()
                                                    .id(SharedString::from(format!("disc-add-{id_base}")))
                                                    .flex_shrink_0()
                                                    .px(px(9.0))
                                                    .py(px(3.0))
                                                    .rounded(px(6.0))
                                                    .bg(rgb(t.sidebar_hover))
                                                    .text_size(px(11.0))
                                                    .text_color(rgb(if already_default { t.text_faint } else { t.accent }))
                                                    .when(!already_default, |e| {
                                                        e.cursor_pointer()
                                                            .hover(move |s| s.bg(rgb(t.accent)).text_color(rgb(0xFFFFFF)))
                                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                                this.add_discovered_remote(&rem_single, None, cx);
                                                            }))
                                                    })
                                                    .child(if already_default {
                                                        lang.pick("Added ✓", "已添加 ✓")
                                                    } else {
                                                        lang.pick("+ Add", "+ 添加")
                                                    })
                                                    .into_any_element()
                                            })
                                    })),
                            )
                            .into_any_element(),
                    }),
            )
    }

    // ---- Top-Left Eye Popover & Pinned Sidebar: Complete Pane & Agent Activity ----

    fn collect_activity_sections(
        &self,
        query: &str,
        lang: Lang,
    ) -> (Vec<(&'static str, u32, Vec<ActivityItem>)>, usize, usize) {
        let t = self.theme;
        let mut tier_waiting: Vec<ActivityItem> = Vec::new();
        let mut tier_working: Vec<ActivityItem> = Vec::new();
        let mut tier_done: Vec<ActivityItem> = Vec::new();
        let mut tier_idle: Vec<ActivityItem> = Vec::new();

        for h in &self.snapshots {
            if h.status != ConnStatus::Online {
                continue;
            }
            for s in &h.sessions {
                let s_label = if s.label.trim().is_empty() {
                    "Default".to_string()
                } else {
                    s.label.clone()
                };
                let Some(v) = h.views.get(&s.session_id) else {
                    continue;
                };
                for w in &v.windows {
                    let rep_meta =
                        representative_block(w, &h.blocks).and_then(|id| h.blocks.get(&id));
                    let tab_label = window_title(w, rep_meta);
                    for b in w.terminal_blocks() {
                        let m = h.blocks.get(&b.block_id);
                        let any_st = m.and_then(|meta| meta.primary_status());
                        let prog = program_name(m);
                        let running_shell = any_st.is_none() && is_running_shell_command(m, &prog);
                        let state_str = any_st
                            .map(|st| st.state.as_str())
                            .unwrap_or(if running_shell { "running" } else { "terminal" });

                        let (priority, reason) = match (state_str, any_st.and_then(|s| s.kind.as_deref())) {
                            ("blocked", Some("permission")) => (6u8, lang.pick("Waiting for permission", "等待授权")),
                            ("blocked", Some("question")) => (6u8, lang.pick("Waiting for answer", "等待回答")),
                            ("blocked", Some("auth")) => (6u8, lang.pick("Waiting for auth", "等待认证")),
                            ("blocked", _) => (6u8, lang.pick("Waiting for you", "等待处理")),
                            ("error", _) => (5u8, lang.pick("Failed", "失败")),
                            ("working", _) => (4u8, lang.pick("Working", "运行中")),
                            ("running", _) => (3u8, lang.pick("Running", "运行中")),
                            ("done", _) => (2u8, lang.pick("Done", "已完成")),
                            ("idle", _) => (2u8, lang.pick("Idle", "空闲")),
                            _ => (0u8, ""),
                        };

                        let detail = match any_st
                            .and_then(|st| st.msg.as_deref())
                            .filter(|msg| !msg.trim().is_empty())
                        {
                            Some(msg) if !reason.is_empty() => format!("{reason} · {msg}"),
                            Some(msg) => msg.to_string(),
                            None if running_shell && !prog.is_empty() => {
                                format!("{reason} · {}", display_program(m))
                            }
                            None => reason.to_string(),
                        };

                        let last_activity_ms = m.map(|meta| meta.status_updated_ms()).unwrap_or(0);
                        let item = ActivityItem {
                            host_id: h.config.id.clone(),
                            session_id: s.session_id.clone(),
                            window_id: w.window_id.clone(),
                            block_id: b.block_id.clone(),
                            host_label: h.config.label.clone(),
                            session_label: s_label.clone(),
                            tab_label: tab_label.clone(),
                            title: block_title(m),
                            detail,
                            program: prog,
                            state: state_str.to_string(),
                            status_priority: priority,
                            last_activity_ms,
                        };

                        match priority {
                            5..=6 => tier_waiting.push(item),
                            3..=4 => tier_working.push(item),
                            2 => tier_done.push(item),
                            _ => tier_idle.push(item),
                        }
                    }
                }
            }
        }

        let query_tokens: Vec<String> = query
            .split_whitespace()
            .map(|tok| tok.to_ascii_lowercase())
            .filter(|tok| !tok.is_empty())
            .collect();
        if !query_tokens.is_empty() {
            let matches_query = |item: &ActivityItem| -> bool {
                let status_aliases = match item.state.as_str() {
                    "blocked" => "blocked waiting permission 等待",
                    "error" => "error failed 错误 失败",
                    "working" => "working running active agent 运行中 工作中",
                    "running" => "working running active shell command 运行中 工作中 终端",
                    "done" => "done finished 已完成 完成",
                    "idle" => "idle 空闲",
                    _ => "terminal shell 终端",
                };
                let hay = format!(
                    "{} {} {} {} {} {} {} {}",
                    item.program,
                    item.title,
                    item.detail,
                    item.host_label,
                    item.session_label,
                    item.tab_label,
                    item.state,
                    status_aliases
                )
                .to_ascii_lowercase();
                query_tokens.iter().all(|tok| hay.contains(tok.as_str()))
            };
            tier_waiting.retain(&matches_query);
            tier_working.retain(&matches_query);
            tier_done.retain(&matches_query);
            tier_idle.retain(&matches_query);
        }

        let sort_items = |list: &mut Vec<ActivityItem>| {
            list.sort_by(|a, b| {
                b.status_priority
                    .cmp(&a.status_priority)
                    .then_with(|| b.last_activity_ms.cmp(&a.last_activity_ms))
                    .then_with(|| a.host_label.cmp(&b.host_label))
                    .then_with(|| a.title.cmp(&b.title))
            });
        };
        sort_items(&mut tier_waiting);
        sort_items(&mut tier_working);
        sort_items(&mut tier_done);
        sort_items(&mut tier_idle);

        let waiting_count = tier_waiting.len();
        let total_count = waiting_count + tier_working.len() + tier_done.len() + tier_idle.len();

        let sections: Vec<(&'static str, u32, Vec<ActivityItem>)> = [
            (lang.pick("WAITING FOR YOU", "等待处理"), t.blocked, tier_waiting),
            (lang.pick("WORKING", "运行中"), t.working, tier_working),
            (lang.pick("DONE", "已完成"), t.online, tier_done),
            (lang.pick("IDLE & TERMINALS", "空闲与终端"), t.text_faint, tier_idle),
        ]
        .into_iter()
        .filter(|(_, _, items)| !items.is_empty())
        .collect();

        (sections, waiting_count, total_count)
    }

    fn collect_git_groups(&self, query: &str) -> (Vec<GitRepoGroup>, usize, usize) {
        let active_wt_key: Option<(String, String)> =
            self.selected_host_id.as_deref().and_then(|hid| {
                let bid = self.focused_block_id.as_deref()?;
                let h = self.snapshots.iter().find(|h| h.config.id == hid)?;
                let pwd = h.blocks.get(bid)?.pwd.as_deref()?;
                let (_, wt) = h.worktree_for_cwd(pwd)?;
                Some((hid.to_string(), crate::git::normalize_path_key(&wt.path)))
            });

        let query_tokens: Vec<String> = query
            .split_whitespace()
            .map(|s| s.to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .collect();
        let has_query = !query_tokens.is_empty();

        let mut groups: Vec<GitRepoGroup> = Vec::new();
        for h in &self.snapshots {
            if h.status != ConnStatus::Online || h.git_repos.is_empty() {
                continue;
            }
            let mut repos: Vec<&crate::git::GitRepoWorktrees> = h.git_repos.values().collect();
            repos.sort_by(|a, b| {
                a.repo_name
                    .to_ascii_lowercase()
                    .cmp(&b.repo_name.to_ascii_lowercase())
            });

            for repo in repos {
                let repo_key = crate::git::normalize_path_key(&repo.repo_root);
                let mut repo_session_id: Option<String> = None;
                for s in &h.sessions {
                    if h.session_git_repos(&s.session_id)
                        .iter()
                        .any(|r| crate::git::normalize_path_key(&r.repo_root) == repo_key)
                    {
                        repo_session_id = Some(s.session_id.clone());
                        break;
                    }
                }
                let fallback_sid = repo_session_id
                    .clone()
                    .or_else(|| h.sessions.first().map(|s| s.session_id.clone()));

                let mut wt_items: Vec<GitWorktreeRow> = Vec::new();
                for wt in &repo.worktrees {
                    let wt_norm = crate::git::normalize_path_key(&wt.path);
                    let mut matched_sid = fallback_sid.clone().unwrap_or_default();
                    let mut matched_slabel = String::new();
                    let mut matched_wid: Option<String> = None;
                    let mut tab_count = 0usize;

                    for s in &h.sessions {
                        let wins = h.session_tabs_in_worktree(&s.session_id, &wt.path);
                        if !wins.is_empty() {
                            if matched_wid.is_none() {
                                matched_sid = s.session_id.clone();
                                matched_slabel = if s.label.trim().is_empty() {
                                    "Default".to_string()
                                } else {
                                    s.label.clone()
                                };
                                matched_wid = wins.first().cloned();
                            }
                            tab_count += wins.len();
                        }
                    }

                    if has_query {
                        let hay = format!(
                            "{} {} {} {} {} {}",
                            h.config.label,
                            repo.repo_name,
                            wt.dir_name,
                            wt.branch,
                            wt.path,
                            matched_slabel
                        )
                        .to_ascii_lowercase();
                        if !query_tokens.iter().all(|tok| hay.contains(tok.as_str())) {
                            continue;
                        }
                    }

                    let is_active = active_wt_key
                        .as_ref()
                        .is_some_and(|(ah, ap)| ah == &h.config.id && ap == &wt_norm);
                    wt_items.push(GitWorktreeRow {
                        path: wt.path.clone(),
                        dir_name: wt.dir_name.clone(),
                        branch: wt.branch.clone(),
                        is_main: wt.is_main,
                        is_active,
                        session_id: matched_sid,
                        session_label: matched_slabel,
                        tab_window_id: matched_wid,
                        tab_count,
                    });
                }

                if !wt_items.is_empty() {
                    groups.push(GitRepoGroup {
                        host_id: h.config.id.clone(),
                        host_label: h.config.label.clone(),
                        default_session_id: fallback_sid,
                        repo_root: repo.repo_root.clone(),
                        repo_name: repo.repo_name.clone(),
                        worktrees: wt_items,
                    });
                }
            }
        }

        let repo_count = groups.len();
        let wt_count: usize = groups.iter().map(|g| g.worktrees.len()).sum();
        (groups, repo_count, wt_count)
    }

    fn render_pinned_waiting_sidebar(
        &self,
        filter_query: &str,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let t = self.theme;
        let lang = self.lang();
        let zh = lang == Lang::Zh;
        let now_ms = now_epoch_ms();
        let has_query = !filter_query.trim().is_empty();
        let (sections, waiting_count, total_count) = self.collect_activity_sections(filter_query, lang);

        div()
            .flex_1()
            .min_h(px(0.0))
            .flex()
            .flex_col()
            .overflow_hidden()
            // Compact pinned header with unpin toggle
            .child(
                div()
                    .pl(px(12.0))
                    .pr(px(4.0))
                    .pt(px(2.0))
                    .pb(px(6.0))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(6.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(t.text))
                                    .truncate()
                                    .child(lang.pick("Activity", "全部状态")),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .px(px(5.0))
                                    .py(px(0.5))
                                    .rounded(px(99.0))
                                    .bg(rgb(t.sidebar_hover))
                                    .text_size(px(9.5))
                                    .text_color(rgb(if waiting_count > 0 { t.blocked } else { t.text_faint }))
                                    .child(if waiting_count > 0 {
                                        format!("{waiting_count}/{total_count}")
                                    } else {
                                        format!("{total_count}")
                                    }),
                            ),
                    )
                    .child(
                        div()
                            .id("pinned-waiting-unpin")
                            .flex_shrink_0()
                            .w(px(22.0))
                            .h(px(22.0))
                            .rounded(px(6.0))
                            .bg(rgba(t.accent_soft))
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .hover(move |s| s.bg(rgba((t.accent << 8) | if t.dark { 0x42 } else { 0x2E })))
                            .tooltip(hover_tooltip(
                                lang.pick("Unpin (back to Sessions)", "取消固定（返回会话列表）"),
                                None,
                                t,
                            ))
                            .on_click(cx.listener(|this, _, _, cx| this.unpin_sidebar_panel(cx)))
                            .child(icon_pin(t.accent, 11.5)),
                    ),
            )
            .child(
                div()
                    .id("sidebar-pinned-waiting-scroll")
                    .flex_1()
                    .min_w(px(0.0))
                    .overflow_y_scroll()
                    .overflow_x_hidden()
                    .pl(px(8.0))
                    .pr(px(2.0))
                    .pb(px(4.0))
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .when(sections.is_empty(), |el| {
                        el.child(
                            div()
                                .py(px(24.0))
                                .px(px(10.0))
                                .flex()
                                .flex_col()
                                .items_center()
                                .gap(px(3.0))
                                .child(
                                    div()
                                        .text_size(px(12.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(rgb(t.text_dim))
                                        .child(if has_query {
                                            lang.pick("No matching panes", "没有匹配的窗格")
                                        } else {
                                            lang.pick("No active panes", "暂无活跃窗格")
                                        }),
                                ),
                        )
                    })
                    .children(sections.into_iter().enumerate().map(|(sec_idx, (title, color, items))| {
                        let count = items.len();
                        div()
                            .w_full()
                            .min_w(px(0.0))
                            .flex()
                            .flex_col()
                            .gap(px(1.5))
                            .when(sec_idx > 0, |el| {
                                el.mt(px(5.0))
                                    .pt(px(6.0))
                                    .border_t_1()
                                    .border_color(rgb(t.border_subtle))
                            })
                            .child(
                                div()
                                    .px(px(6.0))
                                    .py(px(2.0))
                                    .text_size(px(9.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(color))
                                    .child(format!("{title} ({count})")),
                            )
                            .children(items.into_iter().map(|item| {
                                let hid = item.host_id;
                                let sid = item.session_id;
                                let wid = item.window_id;
                                let bid = item.block_id;
                                let is_focused = self.selected_host_id.as_deref() == Some(hid.as_str())
                                    && self.focused_block_id.as_deref() == Some(bid.as_str());
                                let dot_color = match item.state.as_str() {
                                    "blocked" => t.blocked,
                                    "error" => t.error,
                                    "working" | "running" => t.working,
                                    "done" => t.online,
                                    "idle" => t.text_dim,
                                    _ => t.text_faint,
                                };
                                let rel_time = format_relative_time(item.last_activity_ms, now_ms, zh);
                                let sub = if !item.detail.is_empty() {
                                    format!("{} · {}", item.host_label, item.detail)
                                } else {
                                    format!("{} · {}", item.host_label, item.session_label)
                                };
                                let sub_color = if matches!(
                                    item.state.as_str(),
                                    "blocked" | "error" | "working" | "running"
                                ) {
                                    dot_color
                                } else {
                                    t.text_faint
                                };
                                div()
                                    .id(SharedString::from(format!("pin-wait-{hid}-{bid}")))
                                    .w_full()
                                    .min_w(px(0.0))
                                    .px(px(7.0))
                                    .py(px(5.5))
                                    .rounded(px(8.0))
                                    .when(is_focused, |el| {
                                        el.bg(rgb(if t.dark { t.sidebar_active } else { t.tab_active_bg }))
                                    })
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                    .flex()
                                    .items_center()
                                    .gap(px(7.0))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.focus_pane(
                                            hid.clone(),
                                            sid.clone(),
                                            wid.clone(),
                                            bid.clone(),
                                            cx,
                                        );
                                    }))
                                    .child(program_badge(&item.program, &t))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w(px(0.0))
                                            .overflow_hidden()
                                            .flex()
                                            .flex_col()
                                            .gap(px(1.0))
                                            .child(
                                                div()
                                                    .text_size(px(11.5))
                                                    .font_weight(if is_focused {
                                                        FontWeight::SEMIBOLD
                                                    } else {
                                                        FontWeight::MEDIUM
                                                    })
                                                    .text_color(rgb(t.text))
                                                    .truncate()
                                                    .child(item.title),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(10.0))
                                                    .text_color(rgb(sub_color))
                                                    .truncate()
                                                    .child(sub),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .flex_shrink_0()
                                            .flex()
                                            .flex_col()
                                            .items_end()
                                            .gap(px(2.0))
                                            .child(
                                                div()
                                                    .w(px(6.0))
                                                    .h(px(6.0))
                                                    .rounded(px(99.0))
                                                    .bg(rgb(dot_color)),
                                            )
                                            .when(!rel_time.is_empty(), |el| {
                                                el.child(
                                                    div()
                                                        .text_size(px(9.0))
                                                        .text_color(rgb(t.text_faint))
                                                        .child(rel_time),
                                                )
                                            }),
                                    )
                            }))
                    })),
            )
    }

    fn render_pinned_git_sidebar(
        &self,
        filter_query: &str,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let t = self.theme;
        let lang = self.lang();
        let has_query = !filter_query.trim().is_empty();
        let (groups, repo_count, _wt_count) = self.collect_git_groups(filter_query);

        div()
            .flex_1()
            .min_h(px(0.0))
            .flex()
            .flex_col()
            .overflow_hidden()
            // Compact pinned header with unpin toggle
            .child(
                div()
                    .pl(px(12.0))
                    .pr(px(4.0))
                    .pt(px(2.0))
                    .pb(px(6.0))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(6.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(t.text))
                                    .truncate()
                                    .child(lang.pick("Git Projects", "Git 工程")),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .px(px(5.0))
                                    .py(px(0.5))
                                    .rounded(px(99.0))
                                    .bg(rgb(t.sidebar_hover))
                                    .text_size(px(9.5))
                                    .text_color(rgb(t.text_faint))
                                    .child(format!("{repo_count}")),
                            ),
                    )
                    .child(
                        div()
                            .id("pinned-git-unpin")
                            .flex_shrink_0()
                            .w(px(22.0))
                            .h(px(22.0))
                            .rounded(px(6.0))
                            .bg(rgba(t.accent_soft))
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .hover(move |s| s.bg(rgba((t.accent << 8) | if t.dark { 0x42 } else { 0x2E })))
                            .tooltip(hover_tooltip(
                                lang.pick("Unpin (back to Sessions)", "取消固定（返回会话列表）"),
                                None,
                                t,
                            ))
                            .on_click(cx.listener(|this, _, _, cx| this.unpin_sidebar_panel(cx)))
                            .child(icon_pin(t.accent, 11.5)),
                    ),
            )
            .child(
                div()
                    .id("sidebar-pinned-git-scroll")
                    .flex_1()
                    .min_w(px(0.0))
                    .overflow_y_scroll()
                    .overflow_x_hidden()
                    .pl(px(8.0))
                    .pr(px(2.0))
                    .pb(px(4.0))
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .when(groups.is_empty(), |el| {
                        el.child(
                            div()
                                .py(px(24.0))
                                .px(px(10.0))
                                .flex()
                                .flex_col()
                                .items_center()
                                .gap(px(3.0))
                                .child(
                                    div()
                                        .text_size(px(12.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(rgb(t.text_dim))
                                        .child(if has_query {
                                            lang.pick("No matching repos", "没有匹配的 Git 工程")
                                        } else {
                                            lang.pick("No Git repos detected", "暂未检测到 Git 工程")
                                        }),
                                ),
                        )
                    })
                    .children(groups.into_iter().enumerate().map(|(g_idx, group)| {
                        let hid_new = group.host_id.clone();
                        let sid_new = group.default_session_id.clone();
                        let root_new = group.repo_root.clone();
                        let name_new = group.repo_name.clone();
                        let hid_ref = group.host_id.clone();
                        let root_ref = group.repo_root.clone();
                        let repo_group_id = SharedString::from(format!("pin-git-repo-{g_idx}"));
                        div()
                            .w_full()
                            .flex()
                            .flex_col()
                            .gap(px(1.5))
                            .when(g_idx > 0, |el| {
                                el.mt(px(3.0))
                                    .pt(px(6.0))
                                    .border_t_1()
                                    .border_color(rgb(t.border_subtle))
                            })
                            .child(
                                div()
                                    .group(repo_group_id.clone())
                                    .px(px(6.0))
                                    .py(px(2.0))
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(4.0))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w(px(0.0))
                                            .flex()
                                            .items_center()
                                            .gap(px(5.0))
                                            .child(
                                                div()
                                                    .text_size(px(11.5))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(rgb(t.text))
                                                    .truncate()
                                                    .child(group.repo_name.clone()),
                                            )
                                            .child(
                                                div()
                                                    .flex_shrink_0()
                                                    .px(px(4.0))
                                                    .py(px(0.5))
                                                    .rounded(px(4.0))
                                                    .bg(rgb(t.sidebar_hover))
                                                    .text_size(px(9.0))
                                                    .text_color(rgb(t.text_faint))
                                                    .child(group.host_label.clone()),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .flex_shrink_0()
                                            .flex()
                                            .items_center()
                                            .gap(px(1.0))
                                            .child(
                                                div()
                                                    .id(SharedString::from(format!("pin-git-ref-{g_idx}")))
                                                    .w(px(20.0))
                                                    .h(px(20.0))
                                                    .rounded(px(5.0))
                                                    .flex()
                                                    .items_center()
                                                    .justify_center()
                                                    .cursor_pointer()
                                                    .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                                    .tooltip(hover_tooltip(
                                                        lang.pick("Refresh Worktrees", "刷新 Worktree"),
                                                        None,
                                                        t,
                                                    ))
                                                    .on_click(cx.listener(move |this, _, _, _| {
                                                        this.backend.send(HostCommand::RefreshWorktrees {
                                                            host_id: hid_ref.clone(),
                                                            cwd: root_ref.clone(),
                                                        });
                                                    }))
                                                    .child(icon_refresh(t.text_dim, 10.5)),
                                            )
                                            .when_some(sid_new, |el, sid_for_new| {
                                                el.child(
                                                    div()
                                                        .id(SharedString::from(format!("pin-git-add-{g_idx}")))
                                                        .w(px(20.0))
                                                        .h(px(20.0))
                                                        .rounded(px(5.0))
                                                        .flex()
                                                        .items_center()
                                                        .justify_center()
                                                        .cursor_pointer()
                                                        .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                                        .tooltip(hover_tooltip(
                                                            lang.pick("New Worktree…", "新建 Worktree…"),
                                                            None,
                                                            t,
                                                        ))
                                                        .on_click(cx.listener(move |this, _, window, cx| {
                                                            this.open_create_worktree_modal(
                                                                hid_new.clone(),
                                                                sid_for_new.clone(),
                                                                root_new.clone(),
                                                                name_new.clone(),
                                                                window,
                                                                cx,
                                                            );
                                                        }))
                                                        .child(icon_plus(t.text_dim, 11.0)),
                                                )
                                            }),
                                    ),
                            )
                            .children(group.worktrees.into_iter().enumerate().map(|(w_idx, wt)| {
                                let hid_click = group.host_id.clone();
                                let sid_click = wt.session_id.clone();
                                let wid_click = wt.tab_window_id.clone();
                                let path_click = wt.path.clone();
                                let hid_del = group.host_id.clone();
                                let sid_del = wt.session_id.clone();
                                let root_del = group.repo_root.clone();
                                let path_del = wt.path.clone();
                                let dir_del = wt.dir_name.clone();
                                let branch_del = wt.branch.clone();
                                let tab_count = wt.tab_count;
                                let wt_group = SharedString::from(format!("pin-wt-{g_idx}-{w_idx}"));
                                let pill_bg: Hsla = if wt.is_active || !wt.is_main {
                                    rgba((t.accent << 8) | if t.dark { 0x26 } else { 0x1A }).into()
                                } else {
                                    rgb(t.sidebar_hover).into()
                                };
                                let pill_fg = if wt.is_active || !wt.is_main {
                                    t.accent
                                } else {
                                    t.text_dim
                                };
                                let subtitle = if !wt.session_label.is_empty() && tab_count > 0 {
                                    format!("{} · {tab_count}", wt.session_label)
                                } else {
                                    pretty_path(Some(&wt.path)).unwrap_or(wt.path.clone())
                                };
                                div()
                                    .id(SharedString::from(format!("pin-git-wt-{g_idx}-{w_idx}")))
                                    .group(wt_group.clone())
                                    .w_full()
                                    .min_w(px(0.0))
                                    .px(px(7.0))
                                    .py(px(5.0))
                                    .rounded(px(8.0))
                                    .when(wt.is_active, |el| {
                                        el.bg(rgba((t.accent << 8) | if t.dark { 0x1A } else { 0x12 }))
                                    })
                                    .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                    .cursor_pointer()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.0))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if sid_click.is_empty() {
                                            return;
                                        }
                                        this.select_session(hid_click.clone(), sid_click.clone(), cx);
                                        if let Some(ref wid) = wid_click {
                                            this.select_window(wid.clone(), cx);
                                        } else {
                                            this.pending_focus_new_window =
                                                Some((hid_click.clone(), sid_click.clone()));
                                            let shell = this.default_shell_for_host(&hid_click);
                                            this.backend.send(HostCommand::NewWindowAtCwd {
                                                host_id: hid_click.clone(),
                                                session_id: sid_click.clone(),
                                                cwd: path_click.clone(),
                                                shell,
                                            });
                                        }
                                        cx.notify();
                                    }))
                                    .child(icon_git_branch(pill_fg, 11.5))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w(px(0.0))
                                            .flex()
                                            .flex_col()
                                            .gap(px(1.5))
                                            .child(
                                                div()
                                                    .flex()
                                                    .items_center()
                                                    .gap(px(4.0))
                                                    .child(
                                                        div()
                                                            .flex_1()
                                                            .min_w(px(0.0))
                                                            .text_size(px(11.5))
                                                            .font_weight(if wt.is_active {
                                                                FontWeight::SEMIBOLD
                                                            } else {
                                                                FontWeight::MEDIUM
                                                            })
                                                            .text_color(rgb(t.text))
                                                            .truncate()
                                                            .child(wt.dir_name),
                                                    )
                                                    .child(
                                                        div()
                                                            .flex_shrink_0()
                                                            .max_w(px(92.0))
                                                            .px(px(4.5))
                                                            .py(px(0.5))
                                                            .rounded(px(4.0))
                                                            .bg(pill_bg)
                                                            .text_size(px(9.5))
                                                            .text_color(rgb(pill_fg))
                                                            .truncate()
                                                            .child(wt.branch),
                                                    ),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(10.0))
                                                    .text_color(rgb(t.text_faint))
                                                    .truncate()
                                                    .child(subtitle),
                                            ),
                                    )
                                    .when(!wt.is_main && !sid_del.is_empty(), |el| {
                                        el.child(
                                            div()
                                                .id(SharedString::from(format!("pin-git-del-{g_idx}-{w_idx}")))
                                                .flex_shrink_0()
                                                .w(px(18.0))
                                                .h(px(18.0))
                                                .rounded(px(5.0))
                                                .opacity(0.0)
                                                .group_hover(wt_group.clone(), |s| s.opacity(1.0))
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .cursor_pointer()
                                                .hover(move |s| s.bg(rgba((t.error << 8) | 0x24)))
                                                .tooltip(hover_tooltip(
                                                    lang.pick("Delete Worktree…", "删除 Worktree…"),
                                                    None,
                                                    t,
                                                ))
                                                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                                    cx.stop_propagation();
                                                })
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    this.open_delete_worktree_modal(
                                                        hid_del.clone(),
                                                        sid_del.clone(),
                                                        root_del.clone(),
                                                        path_del.clone(),
                                                        dir_del.clone(),
                                                        branch_del.clone(),
                                                        tab_count,
                                                        cx,
                                                    );
                                                }))
                                                .child(icon_close(t.text_faint, 10.0)),
                                        )
                                    })
                            }))
                    })),
            )
    }

    fn render_waiting_popover(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.theme;
        let lang = self.lang();
        let zh = lang == Lang::Zh;
        let now_ms = now_epoch_ms();
        let has_query = !self.waiting_query.trim().is_empty();
        let (sections, waiting_count, total_count) =
            self.collect_activity_sections(&self.waiting_query, lang);

        let render_row = |item: ActivityItem, t: Theme, cx: &mut Context<Self>| {
            let hid = item.host_id;
            let sid = item.session_id;
            let wid = item.window_id;
            let bid = item.block_id;
            let dot_color = match item.state.as_str() {
                "blocked" => t.blocked,
                "error" => t.error,
                "working" | "running" => t.working,
                "done" => t.online,
                "idle" => t.text_dim,
                _ => t.text_faint,
            };
            let rel_time = format_relative_time(item.last_activity_ms, now_ms, zh);
            let breadcrumb = format!("{} · {} · {}", item.host_label, item.session_label, item.tab_label);
            div()
                .id(SharedString::from(format!("wait-item-{hid}-{bid}")))
                .w_full()
                .min_w(px(0.0))
                .px(px(10.0))
                .py(px(7.5))
                .rounded(px(9.0))
                .cursor_pointer()
                .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                .flex()
                .items_center()
                .gap(px(9.0))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.waiting_open = false;
                    this.focus_pane(hid.clone(), sid.clone(), wid.clone(), bid.clone(), cx);
                }))
                .child(program_badge(&item.program, &t))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .overflow_hidden()
                        .flex()
                        .flex_col()
                        .gap(px(1.5))
                        .child(
                            div()
                                .text_size(px(12.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(t.text))
                                .truncate()
                                .child(item.title),
                        )
                        .when(!item.detail.is_empty(), |el| {
                            el.child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(rgb(dot_color))
                                    .truncate()
                                    .child(item.detail),
                            )
                        })
                        .child(
                            div()
                                .text_size(px(10.5))
                                .text_color(rgb(t.text_faint))
                                .truncate()
                                .child(breadcrumb),
                        ),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .when(!rel_time.is_empty(), |el| {
                            el.child(
                                div()
                                    .text_size(px(10.0))
                                    .text_color(rgb(t.text_faint))
                                    .child(rel_time),
                            )
                        })
                        .child(div().w(px(7.0)).h(px(7.0)).rounded(px(99.0)).bg(rgb(dot_color))),
                )
        };

        div()
            .id("waiting-backdrop")
            .occlude()
            .absolute()
            .inset_0()
            .on_scroll(|_, _, cx| cx.stop_propagation())
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.waiting_open = false;
                    cx.notify();
                }),
            )
            .child(
                div()
                    .absolute()
                    .top(px(44.0))
                    .left(px(14.0))
                    .w(px(390.0))
                    .max_h(px(520.0))
                    .rounded(px(12.0))
                    .bg(rgb(t.sidebar_bg))
                    .border_1()
                    .border_color(rgb(t.border))
                    .shadow_lg()
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        div()
                            .px(px(14.0))
                            .py(px(10.0))
                            .border_b_1()
                            .border_color(rgb(t.border_subtle))
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_size(px(13.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(t.text))
                                    .child(lang.pick("Activity Overview", "全部状态与活动")),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(8.0))
                                    .child(
                                        div()
                                            .text_size(px(11.0))
                                            .text_color(rgb(if waiting_count > 0 { t.blocked } else { t.text_faint }))
                                            .child(if waiting_count > 0 {
                                                if zh {
                                                    format!("{waiting_count} 项等待 · 共 {total_count} 窗格")
                                                } else {
                                                    format!("{waiting_count} waiting · {total_count} total")
                                                }
                                            } else if total_count > 0 {
                                                if zh {
                                                    format!("共 {total_count} 个活跃窗格")
                                                } else {
                                                    format!("{total_count} active panes")
                                                }
                                            } else {
                                                lang.pick("No active panes", "暂无活跃窗格").to_string()
                                            }),
                                    )
                                    .child(
                                        div()
                                            .id("waiting-pin-btn")
                                            .w(px(24.0))
                                            .h(px(24.0))
                                            .rounded(px(6.0))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .cursor_pointer()
                                            .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                            .tooltip(hover_tooltip(
                                                lang.pick("Pin to Sidebar", "固定到侧边栏"),
                                                None,
                                                t,
                                            ))
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                let q = this.waiting_query.clone();
                                                this.pin_sidebar_panel(PinnedSidebarPanel::Waiting, q, cx);
                                            }))
                                            .child(icon_pin(t.text_dim, 13.0)),
                                    ),
                            ),
                    )
                    // Keyword filter input bar to quickly find agents/sessions/hosts
                    .child(
                        div()
                            .px(px(12.0))
                            .py(px(8.0))
                            .border_b_1()
                            .border_color(rgb(t.border_subtle))
                            .child(
                                div()
                                    .h(px(30.0))
                                    .px(px(9.0))
                                    .rounded(px(8.0))
                                    .bg(rgb(t.pane_bg))
                                    .border_1()
                                    .border_color(rgb(if has_query { t.accent } else { t.border_subtle }))
                                    .flex()
                                    .items_center()
                                    .gap(px(7.0))
                                    .child(icon_search(t.text_dim, 12.5))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w(px(0.0))
                                            .overflow_hidden()
                                            .text_size(px(12.0))
                                            .text_color(rgb(if self.waiting_query.is_empty() { t.text_faint } else { t.text }))
                                            .truncate()
                                            .child(if self.waiting_query.is_empty() {
                                                lang.pick(
                                                    "Filter agents, sessions, hosts, status…",
                                                    "输入关键字过滤 Agent、会话、主机、状态…",
                                                )
                                                .to_string()
                                            } else {
                                                format!("{}▎", self.waiting_query)
                                            }),
                                    )
                                    .when(!self.waiting_query.is_empty(), |el| {
                                        el.child(
                                            div()
                                                .id("waiting-query-clear")
                                                .w(px(18.0))
                                                .h(px(18.0))
                                                .rounded(px(999.0))
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .cursor_pointer()
                                                .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.waiting_query.clear();
                                                    cx.notify();
                                                }))
                                                .child(icon_close(t.text_dim, 10.5)),
                                        )
                                    }),
                            ),
                    )
                    .child(
                        div()
                            .id("waiting-scroll")
                            .flex_1()
                            .min_w(px(0.0))
                            .overflow_y_scroll()
                            .overflow_x_hidden()
                            .p(px(8.0))
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .when(sections.is_empty(), |el| {
                                el.child(
                                    div()
                                        .py(px(28.0))
                                        .flex()
                                        .flex_col()
                                        .items_center()
                                        .gap(px(4.0))
                                        .child(
                                            div()
                                                .text_size(px(13.0))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(rgb(t.text_dim))
                                                .child(if has_query {
                                                    lang.pick("No matching agents or panes", "没有匹配的 Agent 或窗格")
                                                } else {
                                                    lang.pick("No active panes", "当前没有活跃窗格")
                                                }),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(11.5))
                                                .text_color(rgb(t.text_faint))
                                                .child(if has_query {
                                                    lang.pick("Try another keyword or press Esc to clear.", "试试其他关键字，或按 Esc 清空搜索")
                                                } else {
                                                    lang.pick("All agents and terminals across online hosts appear here.", "所有在线主机的 Agent 与终端窗格都会按状态与最近时间显示在此处")
                                                }),
                                        ),
                                )
                            })
                            .children(sections.into_iter().enumerate().map(|(sec_idx, (title, color, items))| {
                                let count = items.len();
                                div()
                                    .w_full()
                                    .min_w(px(0.0))
                                    .flex()
                                    .flex_col()
                                    .gap(px(2.0))
                                    // Crisp horizontal divider between status tiers
                                    .when(sec_idx > 0, |el| {
                                        el.mt(px(6.0))
                                            .pt(px(8.0))
                                            .border_t_1()
                                            .border_color(rgb(t.border_subtle))
                                    })
                                    .child(
                                        div()
                                            .px(px(8.0))
                                            .py(px(3.0))
                                            .text_size(px(10.0))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(color))
                                            .child(format!("{title} ({count})")),
                                    )
                                    .children(items.into_iter().map(|it| render_row(it, t, cx)))
                            })),
                    )
                    .with_animation(
                        "waiting-pop-in",
                        Animation::new(Duration::from_millis(150)).with_easing(ease_out_quint()),
                        |el, d| el.mt(px(-6.0 * (1.0 - d))).opacity(d),
                    ),
            )
    }

    fn render_git_popover(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.theme;
        let lang = self.lang();
        let zh = lang == Lang::Zh;
        let has_query = !self.git_popover_query.trim().is_empty();
        let (groups, repo_count, wt_count) = self.collect_git_groups(&self.git_popover_query);

        div()
            .id("git-popover-backdrop")
            .occlude()
            .absolute()
            .inset_0()
            .on_scroll(|_, _, cx| cx.stop_propagation())
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.git_popover_open = false;
                    cx.notify();
                }),
            )
            .child(
                div()
                    .absolute()
                    .top(px(44.0))
                    .left(px(14.0))
                    .w(px(410.0))
                    .max_h(px(540.0))
                    .rounded(px(12.0))
                    .bg(rgb(t.sidebar_bg))
                    .border_1()
                    .border_color(rgb(t.border))
                    .shadow_lg()
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        div()
                            .px(px(14.0))
                            .py(px(10.0))
                            .border_b_1()
                            .border_color(rgb(t.border_subtle))
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(7.0))
                                    .child(icon_git_branch(t.accent, 14.0))
                                    .child(
                                        div()
                                            .text_size(px(13.0))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(t.text))
                                            .child(lang.pick("Git Projects & Branches", "Git 工程与分支")),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(8.0))
                                    .child(
                                        div()
                                            .text_size(px(11.0))
                                            .text_color(rgb(t.text_faint))
                                            .child(if repo_count > 0 {
                                                if zh {
                                                    format!("{repo_count} 个工程 · {wt_count} 个 Worktree")
                                                } else {
                                                    format!("{repo_count} repos · {wt_count} worktrees")
                                                }
                                            } else {
                                                lang.pick("None detected", "暂无工程").to_string()
                                            }),
                                    )
                                    .child(
                                        div()
                                            .id("git-pin-btn")
                                            .w(px(24.0))
                                            .h(px(24.0))
                                            .rounded(px(6.0))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .cursor_pointer()
                                            .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                            .tooltip(hover_tooltip(
                                                lang.pick("Pin to Sidebar", "固定到侧边栏"),
                                                None,
                                                t,
                                            ))
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                let q = this.git_popover_query.clone();
                                                this.pin_sidebar_panel(PinnedSidebarPanel::Git, q, cx);
                                            }))
                                            .child(icon_pin(t.text_dim, 13.0)),
                                    ),
                            ),
                    )
                    // Keyword filter bar
                    .child(
                        div()
                            .px(px(12.0))
                            .py(px(8.0))
                            .border_b_1()
                            .border_color(rgb(t.border_subtle))
                            .child(
                                div()
                                    .h(px(30.0))
                                    .px(px(9.0))
                                    .rounded(px(8.0))
                                    .bg(rgb(t.pane_bg))
                                    .border_1()
                                    .border_color(rgb(if has_query { t.accent } else { t.border_subtle }))
                                    .flex()
                                    .items_center()
                                    .gap(px(7.0))
                                    .child(icon_search(t.text_dim, 12.5))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w(px(0.0))
                                            .overflow_hidden()
                                            .text_size(px(12.0))
                                            .text_color(rgb(if self.git_popover_query.is_empty() {
                                                t.text_faint
                                            } else {
                                                t.text
                                            }))
                                            .truncate()
                                            .child(if self.git_popover_query.is_empty() {
                                                lang.pick(
                                                    "Filter repos, branches, worktrees, hosts…",
                                                    "输入关键字过滤工程、分支、Worktree、主机…",
                                                )
                                                .to_string()
                                            } else {
                                                format!("{}▎", self.git_popover_query)
                                            }),
                                    )
                                    .when(!self.git_popover_query.is_empty(), |el| {
                                        el.child(
                                            div()
                                                .id("git-query-clear")
                                                .w(px(18.0))
                                                .h(px(18.0))
                                                .rounded(px(999.0))
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .cursor_pointer()
                                                .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.git_popover_query.clear();
                                                    cx.notify();
                                                }))
                                                .child(icon_close(t.text_dim, 10.0)),
                                        )
                                    }),
                            ),
                    )
                    // Scrollable repo & worktree list
                    .child(
                        div()
                            .id("git-popover-scroll")
                            .flex_1()
                            .max_h(px(430.0))
                            .overflow_y_scroll()
                            .p(px(8.0))
                            .flex()
                            .flex_col()
                            .gap(px(6.0))
                            .when(groups.is_empty(), |el| {
                                el.child(
                                    div()
                                        .py(px(28.0))
                                        .px(px(14.0))
                                        .flex()
                                        .flex_col()
                                        .items_center()
                                        .gap(px(4.0))
                                        .child(
                                            div()
                                                .text_size(px(13.0))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(rgb(t.text_dim))
                                                .child(if has_query {
                                                    lang.pick("No matching repositories", "没有匹配的 Git 工程或分支")
                                                } else {
                                                    lang.pick("No Git repositories detected", "暂未检测到 Git 工程")
                                                }),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(11.5))
                                                .text_color(rgb(t.text_faint))
                                                .child(if has_query {
                                                    lang.pick("Try another keyword or press Esc to clear.", "试试其他关键字，或按 Esc 清空搜索")
                                                } else {
                                                    lang.pick("Open a terminal inside any Git repository to see its branches here.", "在任意终端进入 Git 仓库目录后，这里会自动汇总显示所有工程与分支")
                                                }),
                                        ),
                                )
                            })
                            .children(groups.into_iter().enumerate().map(|(g_idx, group)| {
                                let hid_new = group.host_id.clone();
                                let sid_new = group.default_session_id.clone();
                                let root_new = group.repo_root.clone();
                                let name_new = group.repo_name.clone();
                                let hid_ref = group.host_id.clone();
                                let root_ref = group.repo_root.clone();
                                div()
                                    .w_full()
                                    .flex()
                                    .flex_col()
                                    .gap(px(2.0))
                                    .when(g_idx > 0, |el| {
                                        el.mt(px(4.0))
                                            .pt(px(8.0))
                                            .border_t_1()
                                            .border_color(rgb(t.border_subtle))
                                    })
                                    // Repo header row
                                    .child(
                                        div()
                                            .px(px(8.0))
                                            .py(px(3.0))
                                            .flex()
                                            .items_center()
                                            .justify_between()
                                            .gap(px(6.0))
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w(px(0.0))
                                                    .flex()
                                                    .items_center()
                                                    .gap(px(6.0))
                                                    .child(
                                                        div()
                                                            .text_size(px(12.0))
                                                            .font_weight(FontWeight::SEMIBOLD)
                                                            .text_color(rgb(t.text))
                                                            .truncate()
                                                            .child(group.repo_name.clone()),
                                                    )
                                                    .child(
                                                        div()
                                                            .flex_shrink_0()
                                                            .px(px(5.0))
                                                            .py(px(1.0))
                                                            .rounded(px(4.0))
                                                            .bg(rgb(t.sidebar_hover))
                                                            .text_size(px(10.0))
                                                            .text_color(rgb(t.text_faint))
                                                            .child(group.host_label.clone()),
                                                    ),
                                            )
                                            .child(
                                                div()
                                                    .flex_shrink_0()
                                                    .flex()
                                                    .items_center()
                                                    .gap(px(2.0))
                                                    .child(
                                                        div()
                                                            .id(SharedString::from(format!("git-pop-ref-{g_idx}")))
                                                            .w(px(22.0))
                                                            .h(px(22.0))
                                                            .rounded(px(6.0))
                                                            .flex()
                                                            .items_center()
                                                            .justify_center()
                                                            .cursor_pointer()
                                                            .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                                            .tooltip(hover_tooltip(
                                                                lang.pick("Refresh Worktrees", "刷新 Worktree"),
                                                                None,
                                                                t,
                                                            ))
                                                            .on_click(cx.listener(move |this, _, _, _| {
                                                                this.backend.send(HostCommand::RefreshWorktrees {
                                                                    host_id: hid_ref.clone(),
                                                                    cwd: root_ref.clone(),
                                                                });
                                                            }))
                                                            .child(icon_refresh(t.text_dim, 11.5)),
                                                    )
                                                    .when_some(sid_new, |el, sid_for_new| {
                                                        el.child(
                                                            div()
                                                                .id(SharedString::from(format!("git-pop-add-{g_idx}")))
                                                                .w(px(22.0))
                                                                .h(px(22.0))
                                                                .rounded(px(6.0))
                                                                .flex()
                                                                .items_center()
                                                                .justify_center()
                                                                .cursor_pointer()
                                                                .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                                                .tooltip(hover_tooltip(
                                                                    lang.pick("New Worktree…", "新建 Worktree…"),
                                                                    None,
                                                                    t,
                                                                ))
                                                                .on_click(cx.listener(move |this, _, window, cx| {
                                                                    this.git_popover_open = false;
                                                                    this.open_create_worktree_modal(
                                                                        hid_new.clone(),
                                                                        sid_for_new.clone(),
                                                                        root_new.clone(),
                                                                        name_new.clone(),
                                                                        window,
                                                                        cx,
                                                                    );
                                                                }))
                                                                .child(icon_plus(t.text_dim, 12.0)),
                                                        )
                                                    }),
                                            ),
                                    )
                                    // Worktree rows under this repo
                                    .children(group.worktrees.into_iter().enumerate().map(|(w_idx, wt)| {
                                        let hid_click = group.host_id.clone();
                                        let sid_click = wt.session_id.clone();
                                        let wid_click = wt.tab_window_id.clone();
                                        let path_click = wt.path.clone();
                                        let hid_del = group.host_id.clone();
                                        let sid_del = wt.session_id.clone();
                                        let root_del = group.repo_root.clone();
                                        let path_del = wt.path.clone();
                                        let dir_del = wt.dir_name.clone();
                                        let branch_del = wt.branch.clone();
                                        let tab_count = wt.tab_count;
                                        let pill_bg: Hsla = if wt.is_active || !wt.is_main {
                                            rgba((t.accent << 8) | if t.dark { 0x26 } else { 0x1A }).into()
                                        } else {
                                            rgb(t.sidebar_hover).into()
                                        };
                                        let pill_fg = if wt.is_active || !wt.is_main {
                                            t.accent
                                        } else {
                                            t.text_dim
                                        };
                                        div()
                                            .id(SharedString::from(format!("git-pop-wt-{g_idx}-{w_idx}")))
                                            .w_full()
                                            .px(px(10.0))
                                            .py(px(6.5))
                                            .rounded(px(8.0))
                                            .when(wt.is_active, |el| {
                                                el.bg(rgba((t.accent << 8) | if t.dark { 0x1A } else { 0x12 }))
                                            })
                                            .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                            .cursor_pointer()
                                            .flex()
                                            .items_center()
                                            .gap(px(8.0))
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.git_popover_open = false;
                                                if sid_click.is_empty() {
                                                    cx.notify();
                                                    return;
                                                }
                                                this.select_session(hid_click.clone(), sid_click.clone(), cx);
                                                if let Some(ref wid) = wid_click {
                                                    this.select_window(wid.clone(), cx);
                                                } else {
                                                    this.pending_focus_new_window =
                                                        Some((hid_click.clone(), sid_click.clone()));
                                                    let shell = this.default_shell_for_host(&hid_click);
                                                    this.backend.send(HostCommand::NewWindowAtCwd {
                                                        host_id: hid_click.clone(),
                                                        session_id: sid_click.clone(),
                                                        cwd: path_click.clone(),
                                                        shell,
                                                    });
                                                }
                                                cx.notify();
                                            }))
                                            .child(icon_git_branch(pill_fg, 12.5))
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w(px(0.0))
                                                    .flex()
                                                    .flex_col()
                                                    .gap(px(1.0))
                                                    .child(
                                                        div()
                                                            .flex()
                                                            .items_center()
                                                            .gap(px(6.0))
                                                            .child(
                                                                div()
                                                                    .text_size(px(12.0))
                                                                    .font_weight(if wt.is_active {
                                                                        FontWeight::SEMIBOLD
                                                                    } else {
                                                                        FontWeight::MEDIUM
                                                                    })
                                                                    .text_color(rgb(t.text))
                                                                    .truncate()
                                                                    .child(wt.dir_name),
                                                            )
                                                            .child(
                                                                div()
                                                                    .flex_shrink_0()
                                                                    .max_w(px(140.0))
                                                                    .px(px(5.5))
                                                                    .py(px(1.0))
                                                                    .rounded(px(4.0))
                                                                    .bg(pill_bg)
                                                                    .text_size(px(10.5))
                                                                    .text_color(rgb(pill_fg))
                                                                    .truncate()
                                                                    .child(wt.branch),
                                                            ),
                                                    )
                                                    .child(
                                                        div()
                                                            .text_size(px(10.5))
                                                            .text_color(rgb(t.text_faint))
                                                            .truncate()
                                                            .child(if !wt.session_label.is_empty() && tab_count > 0 {
                                                                format!(
                                                                    "{} · {} ({})",
                                                                    wt.session_label, wt.path, tab_count
                                                                )
                                                            } else {
                                                                wt.path
                                                            }),
                                                    ),
                                            )
                                            .when(!wt.is_main && !sid_del.is_empty(), |el| {
                                                el.child(
                                                    div()
                                                        .id(SharedString::from(format!("git-pop-del-{g_idx}-{w_idx}")))
                                                        .flex_shrink_0()
                                                        .w(px(22.0))
                                                        .h(px(22.0))
                                                        .rounded(px(6.0))
                                                        .flex()
                                                        .items_center()
                                                        .justify_center()
                                                        .cursor_pointer()
                                                        .hover(move |s| s.bg(rgba((t.error << 8) | 0x24)))
                                                        .tooltip(hover_tooltip(
                                                            lang.pick("Delete Worktree…", "删除 Worktree…"),
                                                            None,
                                                            t,
                                                        ))
                                                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                                            cx.stop_propagation();
                                                        })
                                                        .on_click(cx.listener(move |this, _, _, cx| {
                                                            cx.stop_propagation();
                                                            this.git_popover_open = false;
                                                            this.open_delete_worktree_modal(
                                                                hid_del.clone(),
                                                                sid_del.clone(),
                                                                root_del.clone(),
                                                                path_del.clone(),
                                                                dir_del.clone(),
                                                                branch_del.clone(),
                                                                tab_count,
                                                                cx,
                                                            );
                                                        }))
                                                        .child(icon_close(t.text_faint, 11.0)),
                                                )
                                            })
                                    }))
                            })),
                    )
                    .with_animation(
                        "git-pop-in",
                        Animation::new(Duration::from_millis(150)).with_easing(ease_out_quint()),
                        |el, d| el.mt(px(-6.0 * (1.0 - d))).opacity(d),
                    ),
            )
    }

    // ---- Pane Header Worktree Hover Dropdown (Compact List + Grouped Multi-Panes + Create) ----

    fn render_pane_wt_hover_menu(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(ref st) = self.hovered_pane_wt_menu else {
            return div().into_any_element();
        };
        let Some(host) = self.snapshots.iter().find(|h| h.config.id == st.host_id) else {
            return div().into_any_element();
        };
        let repo_key = crate::git::normalize_path_key(&st.repo_root);
        let Some(repo) = host.git_repos.get(&repo_key) else {
            return div().into_any_element();
        };

        let t = self.theme;
        let lang = self.lang();
        let vp = window.viewport_size();
        let menu_w = 264.0f32;
        let x = (f32::from(st.anchor.x) - menu_w)
            .min((f32::from(vp.width) - menu_w - 10.0).max(10.0))
            .max(10.0);
        let y = f32::from(st.anchor.y).max(8.0);
        let max_scroll_h = (f32::from(vp.height) - y - 64.0).clamp(120.0, 340.0);

        let hid_ref = st.host_id.clone();
        let root_ref = repo.repo_root.clone();
        let hid_create = st.host_id.clone();
        let sid_create = st.session_id.clone();
        let root_create = repo.repo_root.clone();
        let name_create = repo.repo_name.clone();

        let wt_rows: Vec<AnyElement> = repo
            .worktrees
            .iter()
            .enumerate()
            .map(|(w_idx, wt)| {
                let wt_norm = crate::git::normalize_path_key(&wt.path);
                let is_current = wt_norm == st.active_wt_norm;
                let panes = host.panes_in_worktree(&wt.path, Some(&st.session_id));
                let pane_count = panes.len();
                let first_pane = panes.first().cloned();
                let single_pane = if pane_count == 1 {
                    panes.first().cloned()
                } else {
                    None
                };
                let tab_count = host.session_tabs_in_worktree(&st.session_id, &wt.path).len();

                let fg = if is_current { t.accent } else { t.text };
                let icon_fg = if is_current { t.accent } else { t.text_dim };
                let row_bg: Hsla = if is_current {
                    rgba((t.accent << 8) | if t.dark { 0x1A } else { 0x12 }).into()
                } else {
                    rgba(0x00000000).into()
                };
                let extra_dir: Option<String> = if !wt.dir_name.eq_ignore_ascii_case(&wt.branch)
                    && !wt.dir_name.eq_ignore_ascii_case(&repo.repo_name)
                {
                    Some(wt.dir_name.clone())
                } else {
                    None
                };

                let hid_wt = st.host_id.clone();
                let sid_wt = st.session_id.clone();
                let path_wt = wt.path.clone();

                let hid_new_tab = st.host_id.clone();
                let sid_new_tab = st.session_id.clone();
                let path_new_tab = wt.path.clone();

                let hid_del = st.host_id.clone();
                let sid_del = st.session_id.clone();
                let root_del = repo.repo_root.clone();
                let path_del = wt.path.clone();
                let dir_del = wt.dir_name.clone();
                let branch_del = wt.branch.clone();

                let pane_els: Vec<AnyElement> = if pane_count > 1 {
                    panes
                        .into_iter()
                        .enumerate()
                        .map(|(p_idx, p)| {
                            let is_this_pane =
                                p.block_id == st.block_id && p.session_id == st.session_id;
                            let other_session = if p.session_id != st.session_id {
                                Some(p.session_label.clone())
                            } else {
                                None
                            };
                            let hid_p = st.host_id.clone();
                            let sid_p = p.session_id.clone();
                            let wid_p = p.window_id.clone();
                            let bid_p = p.block_id.clone();
                            let status_kind = resolve_icon_status_kind(p.state.as_deref(), false);

                            div()
                                .id(SharedString::from(format!("pwt-pane-{w_idx}-{p_idx}")))
                                .w_full()
                                .px(px(6.0))
                                .py(px(3.5))
                                .rounded(px(5.5))
                                .cursor_pointer()
                                .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.focus_pane(
                                        hid_p.clone(),
                                        sid_p.clone(),
                                        wid_p.clone(),
                                        bid_p.clone(),
                                        cx,
                                    );
                                }))
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .w(px(14.0))
                                        .h(px(14.0))
                                        .child(pane_corner_badge(&p.program, 14.0, &t, status_kind)),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.0))
                                        .text_size(px(11.0))
                                        .font_weight(if is_this_pane {
                                            FontWeight::SEMIBOLD
                                        } else {
                                            FontWeight::NORMAL
                                        })
                                        .text_color(rgb(if is_this_pane { t.accent } else { t.text_dim }))
                                        .truncate()
                                        .child(p.pane_title),
                                )
                                .when_some(other_session, |el, slabel| {
                                    el.child(
                                        div()
                                            .flex_shrink_0()
                                            .max_w(px(72.0))
                                            .text_size(px(9.5))
                                            .text_color(rgb(t.text_faint))
                                            .truncate()
                                            .child(slabel),
                                    )
                                })
                                .into_any_element()
                        })
                        .collect()
                } else {
                    Vec::new()
                };

                let wt_row_group = SharedString::from(format!("pwt-grp-{w_idx}"));

                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap(px(1.0))
                    .child(
                        div()
                            .id(SharedString::from(format!("pwt-row-{w_idx}")))
                            .group(wt_row_group.clone())
                            .w_full()
                            .px(px(7.0))
                            .py(px(5.0))
                            .rounded(px(6.5))
                            .bg(row_bg)
                            .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.hovered_pane_wt_menu = None;
                                if let Some(ref p) = first_pane {
                                    this.focus_pane(
                                        hid_wt.clone(),
                                        p.session_id.clone(),
                                        p.window_id.clone(),
                                        p.block_id.clone(),
                                        cx,
                                    );
                                } else {
                                    this.select_session(hid_wt.clone(), sid_wt.clone(), cx);
                                    this.pending_focus_new_window =
                                        Some((hid_wt.clone(), sid_wt.clone()));
                                    let shell = this.default_shell_for_host(&hid_wt);
                                    this.backend.send(HostCommand::NewWindowAtCwd {
                                        host_id: hid_wt.clone(),
                                        session_id: sid_wt.clone(),
                                        cwd: path_wt.clone(),
                                        shell,
                                    });
                                    cx.notify();
                                }
                            }))
                            .child(icon_git_branch(icon_fg, 11.5))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .flex()
                                    .items_center()
                                    .gap(px(5.0))
                                    .child(
                                        div()
                                            .min_w(px(0.0))
                                            .text_size(px(12.0))
                                            .font_weight(if is_current {
                                                FontWeight::SEMIBOLD
                                            } else {
                                                FontWeight::NORMAL
                                            })
                                            .text_color(rgb(fg))
                                            .truncate()
                                            .child(wt.branch.clone()),
                                    )
                                    .when_some(extra_dir, |el, d| {
                                        el.child(
                                            div()
                                                .flex_shrink_0()
                                                .max_w(px(74.0))
                                                .text_size(px(10.0))
                                                .text_color(rgb(t.text_faint))
                                                .truncate()
                                                .child(d),
                                        )
                                    }),
                            )
                            .when_some(single_pane, |el, p| {
                                let sk = resolve_icon_status_kind(p.state.as_deref(), false);
                                el.child(
                                    div()
                                        .flex_shrink_0()
                                        .w(px(14.0))
                                        .h(px(14.0))
                                        .child(pane_corner_badge(&p.program, 14.0, &t, sk)),
                                )
                            })
                            .when(pane_count > 1, |el| {
                                el.child(
                                    div()
                                        .flex_shrink_0()
                                        .text_size(px(10.0))
                                        .text_color(rgb(t.text_faint))
                                        .child(format!("{pane_count}")),
                                )
                            })
                            // Subtle hover actions: + New Tab / × Delete
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .flex()
                                    .items_center()
                                    .gap(px(1.0))
                                    .opacity(0.45)
                                    .group_hover(wt_row_group, |s| s.opacity(1.0))
                                    .child(
                                        div()
                                            .id(SharedString::from(format!("pwt-newtab-{w_idx}")))
                                            .w(px(18.0))
                                            .h(px(18.0))
                                            .rounded(px(4.5))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .cursor_pointer()
                                            .hover(move |s| s.bg(rgb(t.sidebar_active)))
                                            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                                cx.stop_propagation();
                                            })
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                cx.stop_propagation();
                                                this.hovered_pane_wt_menu = None;
                                                this.select_session(
                                                    hid_new_tab.clone(),
                                                    sid_new_tab.clone(),
                                                    cx,
                                                );
                                                this.pending_focus_new_window =
                                                    Some((hid_new_tab.clone(), sid_new_tab.clone()));
                                                let shell = this.default_shell_for_host(&hid_new_tab);
                                                this.backend.send(HostCommand::NewWindowAtCwd {
                                                    host_id: hid_new_tab.clone(),
                                                    session_id: sid_new_tab.clone(),
                                                    cwd: path_new_tab.clone(),
                                                    shell,
                                                });
                                                cx.notify();
                                            }))
                                            .child(icon_plus(t.text_dim, 10.5)),
                                    )
                                    .when(!wt.is_main, |el| {
                                        el.child(
                                            div()
                                                .id(SharedString::from(format!("pwt-del-{w_idx}")))
                                                .w(px(18.0))
                                                .h(px(18.0))
                                                .rounded(px(4.5))
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .cursor_pointer()
                                                .hover(move |s| {
                                                    s.bg(rgba((t.error << 8) | 0x24))
                                                })
                                                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                                    cx.stop_propagation();
                                                })
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    this.open_delete_worktree_modal(
                                                        hid_del.clone(),
                                                        sid_del.clone(),
                                                        root_del.clone(),
                                                        path_del.clone(),
                                                        dir_del.clone(),
                                                        branch_del.clone(),
                                                        tab_count,
                                                        cx,
                                                    );
                                                }))
                                                .child(icon_close(t.text_faint, 10.0)),
                                        )
                                    }),
                            ),
                    )
                    // Grouped panes when this worktree has 2+ panes
                    .when(!pane_els.is_empty(), |el| {
                        el.child(
                            div()
                                .ml(px(12.0))
                                .pl(px(7.0))
                                .border_l_1()
                                .border_color(rgb(t.border_subtle))
                                .flex()
                                .flex_col()
                                .gap(px(1.0))
                                .children(pane_els),
                        )
                    })
                    .into_any_element()
            })
            .collect();

        div()
            .id("pane-wt-hover-wrapper")
            .occlude()
            .absolute()
            .left(px(x))
            .top(px(y))
            .pt(px(5.0))
            .on_scroll(|_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                this.hover_pane_wt_menu(*hovered, cx);
            }))
            .child(
                div()
                    .id("pane-wt-hover-card")
                    .w(px(menu_w))
                    .rounded(px(10.0))
                    .bg(rgb(t.sidebar_bg))
                    .border_1()
                    .border_color(rgb(t.border))
                    .shadow_lg()
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    // Compact scrollable worktree list
                    .child(
                        div()
                            .id("pane-wt-hover-scroll")
                            .max_h(px(max_scroll_h))
                            .overflow_y_scroll()
                            .p(px(5.0))
                            .flex()
                            .flex_col()
                            .gap(px(1.5))
                            .children(wt_rows),
                    )
                    // Minimal footer: New Worktree + Refresh
                    .child(
                        div()
                            .px(px(5.0))
                            .py(px(4.0))
                            .border_t_1()
                            .border_color(rgb(t.border_subtle))
                            .flex()
                            .items_center()
                            .gap(px(4.0))
                            .child(
                                div()
                                    .id("pwt-create-btn")
                                    .flex_1()
                                    .px(px(7.0))
                                    .py(px(4.5))
                                    .rounded(px(6.0))
                                    .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                    .cursor_pointer()
                                    .flex()
                                    .items_center()
                                    .gap(px(5.5))
                                    .text_size(px(11.5))
                                    .text_color(rgb(t.text_dim))
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.open_create_worktree_modal(
                                            hid_create.clone(),
                                            sid_create.clone(),
                                            root_create.clone(),
                                            name_create.clone(),
                                            window,
                                            cx,
                                        );
                                    }))
                                    .child(icon_plus(t.text_dim, 11.0))
                                    .child(lang.pick("New Worktree…", "新建 Worktree…")),
                            )
                            .child(
                                div()
                                    .id("pwt-refresh-btn")
                                    .flex_shrink_0()
                                    .w(px(22.0))
                                    .h(px(22.0))
                                    .rounded(px(5.5))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                    .on_click(cx.listener(move |this, _, _, _| {
                                        this.backend.send(HostCommand::RefreshWorktrees {
                                            host_id: hid_ref.clone(),
                                            cwd: root_ref.clone(),
                                        });
                                    }))
                                    .child(icon_refresh(t.text_faint, 11.0)),
                            ),
                    )
                    .with_animation(
                        "pane-wt-hover-in",
                        Animation::new(Duration::from_millis(120)).with_easing(ease_out_quint()),
                        |el, d| el.mt(px(-4.0 * (1.0 - d))).opacity(d),
                    ),
            )
            .into_any_element()
    }

    // ---- Top-Left ⌘ Action Menu (Multi-Shortcut Editing + Conflict Confirmation) ----

    fn render_action_menu(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.theme;
        let lang = self.lang();
        let items = self.filtered_actions();
        let selected_idx = self.action_selected_idx.min(items.len().saturating_sub(1));
        let recording = self.recording_shortcut;
        let conflict = self.shortcut_conflict.clone();
        let q_low = self.action_query.trim().to_ascii_lowercase();
        let active_shell_target: Option<(String, String, Vec<ShellProfile>)> =
            if let (Some(hid), Some(sid)) = (
                self.selected_host_id.clone(),
                self.selected_session_id.clone(),
            ) {
                self.snapshots
                    .iter()
                    .find(|h| h.config.id == hid)
                    .map(|h| {
                        let matched: Vec<ShellProfile> = h
                            .shell_catalog
                            .profiles
                            .iter()
                            .filter(|p| {
                                if q_low.is_empty() {
                                    true
                                } else {
                                    let hay = format!(
                                        "new tab shell {} {} {}",
                                        p.label.to_ascii_lowercase(),
                                        p.id.to_ascii_lowercase(),
                                        p.short_tag()
                                    );
                                    q_low.split_whitespace().all(|tok| hay.contains(tok))
                                }
                            })
                            .cloned()
                            .collect();
                        (hid, sid, matched)
                    })
                    .filter(|(_, _, list)| !list.is_empty())
            } else {
                None
            };
        let shell_action_rows: Vec<AnyElement> =
            if let Some((hid_sh, sid_sh, profiles)) = active_shell_target {
                let mut rows: Vec<AnyElement> = Vec::with_capacity(profiles.len() + 1);
                rows.push(
                    div()
                        .px(px(10.0))
                        .pt(px(8.0))
                        .pb(px(3.0))
                        .text_size(px(10.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(t.text_faint))
                        .child(lang.pick("SHELLS ON THIS HOST", "当前主机可用 Shell"))
                        .into_any_element(),
                );
                for (sidx, prof) in profiles.into_iter().enumerate() {
                    let hid_p = hid_sh.clone();
                    let sid_p = sid_sh.clone();
                    let tag = prof.short_tag();
                    let lbl = prof.label.clone();
                    rows.push(
                        div()
                            .id(SharedString::from(format!("act-shell-{sidx}")))
                            .px(px(10.0))
                            .py(px(7.0))
                            .rounded(px(9.0))
                            .cursor_pointer()
                            .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(8.0))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.action_menu_open = false;
                                this.pending_focus_new_window = Some((hid_p.clone(), sid_p.clone()));
                                this.backend.send(HostCommand::NewWindow {
                                    host_id: hid_p.clone(),
                                    session_id: sid_p.clone(),
                                    anchor_block_id: this.focused_block_id.clone(),
                                    shell: Some(prof.clone()),
                                });
                                cx.notify();
                            }))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(8.0))
                                    .child(
                                        div()
                                            .w(px(30.0))
                                            .h(px(18.0))
                                            .rounded(px(4.0))
                                            .bg(rgb(t.sidebar_active))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .text_size(px(9.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(rgb(t.accent))
                                            .child(tag),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(12.5))
                                            .text_color(rgb(t.text))
                                            .child(if lang == Lang::Zh {
                                                format!("新建标签页 · {lbl}")
                                            } else {
                                                format!("New Tab · {lbl}")
                                            }),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(px(10.5))
                                    .text_color(rgb(t.text_faint))
                                    .child("Shell"),
                            )
                            .into_any_element(),
                    );
                }
                rows
            } else {
                Vec::new()
            };
        let has_shell_rows = !shell_action_rows.is_empty();

        div()
            .id("action-menu-backdrop")
            .occlude()
            .absolute()
            .inset_0()
            .bg(rgba(0x00000055))
            .flex()
            .items_start()
            .justify_center()
            .pt(px(64.0))
            .on_scroll(|_, _, cx| cx.stop_propagation())
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.action_menu_open = false;
                    this.recording_shortcut = None;
                    this.shortcut_conflict = None;
                    cx.notify();
                }),
            )
            .child(
                div()
                    .w(px(580.0))
                    .max_h(px(520.0))
                    .rounded(px(14.0))
                    .bg(rgb(t.sidebar_bg))
                    .border_1()
                    .border_color(rgb(t.border))
                    .shadow_lg()
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    // Search header (supports bilingual English + current language & shortcut queries like "cmd t" / "alt t")
                    .child(
                        div()
                            .h(px(46.0))
                            .px(px(14.0))
                            .border_b_1()
                            .border_color(rgb(t.border_subtle))
                            .flex()
                            .items_center()
                            .gap(px(9.0))
                            .child(icon_search(t.text_dim, 14.0))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .overflow_hidden()
                                    .text_size(px(13.0))
                                    .text_color(rgb(if self.action_query.is_empty() { t.text_faint } else { t.text }))
                                    .truncate()
                                    .child(if self.action_query.is_empty() {
                                        lang.pick(
                                            "Search actions or shortcuts (e.g. new tab, cmd t, alt t)…",
                                            "搜索操作或快捷键（支持中英文，如 new tab、cmd t、alt t）…",
                                        )
                                        .to_string()
                                    } else {
                                        format!("{}▎", self.action_query)
                                    }),
                            )
                            .when(!self.action_query.is_empty(), |el| {
                                el.child(
                                    div()
                                        .id("action-query-clear")
                                        .w(px(20.0))
                                        .h(px(20.0))
                                        .rounded(px(999.0))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .cursor_pointer()
                                        .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.action_query.clear();
                                            this.action_selected_idx = 0;
                                            cx.notify();
                                        }))
                                        .child(icon_close(t.text_dim, 11.0)),
                                )
                            }),
                    )
                    // Inline Conflict Confirmation Banner when a newly recorded shortcut collides with another action!
                    .when_some(conflict, |el, pending| {
                        let sc_str = pending.shortcut.display_caps().join("");
                        let conflict_names: Vec<&str> = pending
                            .conflicts
                            .iter()
                            .map(|&a| lang.action_title(a))
                            .collect();
                        let conflict_list = conflict_names.join(", ");
                        let target_name = lang.action_title(pending.target_action);
                        let msg = if lang == Lang::Zh {
                            format!("快捷键 {sc_str} 已被「{conflict_list}」占用，是否删除冲突快捷键并绑定到「{target_name}」？")
                        } else {
                            format!("{sc_str} is already bound to {conflict_list}. Remove the conflicting shortcut and bind to {target_name}?")
                        };
                        let pending_confirm = pending.clone();
                        el.child(
                            div()
                                .w_full()
                                .px(px(14.0))
                                .py(px(10.0))
                                .bg(rgba((t.blocked << 8) | 0x22))
                                .border_b_1()
                                .border_color(rgba((t.blocked << 8) | 0x66))
                                .flex()
                                .flex_col()
                                .gap(px(8.0))
                                .child(
                                    div()
                                        .w_full()
                                        .text_size(px(12.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(rgb(t.text))
                                        .child(msg),
                                )
                                .child(
                                    div()
                                        .w_full()
                                        .flex()
                                        .items_center()
                                        .justify_end()
                                        .gap(px(8.0))
                                        .child(
                                            div()
                                                .id("conflict-cancel")
                                                .h(px(26.0))
                                                .px(px(10.0))
                                                .rounded(px(6.0))
                                                .bg(rgb(t.sidebar_hover))
                                                .flex()
                                                .items_center()
                                                .text_size(px(11.5))
                                                .text_color(rgb(t.text_dim))
                                                .cursor_pointer()
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.shortcut_conflict = None;
                                                    cx.notify();
                                                }))
                                                .child(lang.pick("Cancel (Esc)", "取消 (Esc)")),
                                        )
                                        .child(
                                            div()
                                                .id("conflict-confirm")
                                                .h(px(26.0))
                                                .px(px(12.0))
                                                .rounded(px(6.0))
                                                .bg(rgb(t.accent))
                                                .flex()
                                                .items_center()
                                                .text_size(px(11.5))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(rgb(0xFFFFFF))
                                                .cursor_pointer()
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    this.config.assign_shortcut(
                                                        pending_confirm.target_action,
                                                        pending_confirm.replace_idx,
                                                        pending_confirm.shortcut.clone(),
                                                        true,
                                                    );
                                                    let _ = this.config.save();
                                                    this.shortcut_conflict = None;
                                                    cx.notify();
                                                }))
                                                .child(lang.pick("Remove Conflict & Bind (↵)", "删除冲突并绑定 (↵)")),
                                        ),
                                ),
                        )
                    })
                    // Scrollable action rows supporting multiple shortcuts per action + individual unbind + add
                    .child(
                        div()
                            .id("action-menu-scroll")
                            .flex_1()
                            .min_w(px(0.0))
                            .overflow_y_scroll()
                            .overflow_x_hidden()
                            .p(px(8.0))
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .when(items.is_empty() && !has_shell_rows, |el| {
                                el.child(
                                    div()
                                        .py(px(24.0))
                                        .flex()
                                        .justify_center()
                                        .text_size(px(12.5))
                                        .text_color(rgb(t.text_faint))
                                        .child(lang.pick("No matching actions", "没有匹配的操作")),
                                )
                            })
                            .children(items.into_iter().enumerate().map(|(idx, action)| {
                                let is_sel = idx == selected_idx;
                                let rec_this = recording.and_then(|(a, slot)| (a == action).then_some(slot));
                                let shortcuts = self.config.shortcuts_for(action);
                                let row_group = SharedString::from(format!("act-row-{}", action.id()));

                                div()
                                    .id(SharedString::from(format!("act-{}", action.id())))
                                    .group(row_group.clone())
                                    .px(px(10.0))
                                    .py(px(7.0))
                                    .rounded(px(9.0))
                                    .when(rec_this.is_some(), |el| {
                                        el.bg(rgba(t.accent_soft))
                                            .border_1()
                                            .border_color(rgb(t.accent))
                                    })
                                    .when(rec_this.is_none() && is_sel, |el| el.bg(rgb(t.sidebar_active)))
                                    .when(rec_this.is_none() && !is_sel, |el| el.hover(move |s| s.bg(rgb(t.sidebar_hover))))
                                    .cursor_pointer()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(8.0))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        if this.recording_shortcut.is_some() || this.shortcut_conflict.is_some() {
                                            this.recording_shortcut = None;
                                            this.shortcut_conflict = None;
                                            cx.notify();
                                            return;
                                        }
                                        this.action_menu_open = false;
                                        this.run_action(action, window, cx);
                                        cx.notify();
                                    }))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w(px(0.0))
                                            .flex()
                                            .items_center()
                                            .gap(px(8.0))
                                            .overflow_hidden()
                                            .child(
                                                div()
                                                    .text_size(px(12.5))
                                                    .font_weight(if is_sel || rec_this.is_some() { FontWeight::MEDIUM } else { FontWeight::NORMAL })
                                                    .text_color(rgb(t.text))
                                                    .truncate()
                                                    .child(lang.action_title(action)),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(10.5))
                                                    .text_color(rgb(t.text_faint))
                                                    .child(lang.action_category(action)),
                                            ),
                                    )
                                    // Multi-shortcut keycap pills + individual × remove + "+" add shortcut button
                                    .child(
                                        div()
                                            .flex_shrink_0()
                                            .flex()
                                            .items_center()
                                            .gap(px(5.0))
                                            .children(shortcuts.iter().enumerate().map(|(sc_idx, sc)| {
                                                let is_rec_slot = rec_this == Some(Some(sc_idx));
                                                if is_rec_slot {
                                                    div()
                                                        .id(SharedString::from(format!("bind-{}-{sc_idx}", action.id())))
                                                        .px(px(7.0))
                                                        .py(px(3.0))
                                                        .rounded(px(6.0))
                                                        .bg(rgb(t.accent))
                                                        .text_size(px(11.0))
                                                        .font_weight(FontWeight::MEDIUM)
                                                        .text_color(rgb(0xFFFFFF))
                                                        .child(lang.pick("Press keys… (⌫ remove)", "请按快捷键… (⌫ 删除)"))
                                                        .into_any_element()
                                                } else {
                                                    div()
                                                        .id(SharedString::from(format!("bind-{}-{sc_idx}", action.id())))
                                                        .pl(px(4.0))
                                                        .pr(px(3.0))
                                                        .py(px(2.0))
                                                        .rounded(px(6.0))
                                                        .bg(rgb(t.pane_bg))
                                                        .border_1()
                                                        .border_color(rgb(t.border_subtle))
                                                        .hover(move |s| s.border_color(rgb(t.accent)))
                                                        .cursor_pointer()
                                                        .flex()
                                                        .items_center()
                                                        .gap(px(3.0))
                                                        .tooltip(hover_tooltip(
                                                            lang.pick("Click to rebind shortcut", "点击修改此快捷键"),
                                                            None,
                                                            t,
                                                        ))
                                                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                                        .on_click(cx.listener(move |this, _, _, cx| {
                                                            cx.stop_propagation();
                                                            this.shortcut_conflict = None;
                                                            this.recording_shortcut = Some((action, Some(sc_idx)));
                                                            this.action_selected_idx = idx;
                                                            cx.notify();
                                                        }))
                                                        .children(sc.display_caps().into_iter().map(|cap| {
                                                            div()
                                                                .min_w(px(16.0))
                                                                .px(px(3.0))
                                                                .flex()
                                                                .items_center()
                                                                .justify_center()
                                                                .text_size(px(10.5))
                                                                .font_weight(FontWeight::MEDIUM)
                                                                .text_color(rgb(t.text_dim))
                                                                .child(cap)
                                                        }))
                                                        // Direct × cancel/unbind button for this shortcut
                                                        .child(
                                                            div()
                                                                .id(SharedString::from(format!("unbind-{}-{sc_idx}", action.id())))
                                                                .w(px(15.0))
                                                                .h(px(15.0))
                                                                .rounded(px(4.0))
                                                                .flex()
                                                                .items_center()
                                                                .justify_center()
                                                                .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                                                .tooltip(hover_tooltip(
                                                                    lang.pick("Remove shortcut", "取消此快捷键"),
                                                                    None,
                                                                    t,
                                                                ))
                                                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                                    cx.stop_propagation();
                                                                    this.recording_shortcut = None;
                                                                    this.shortcut_conflict = None;
                                                                    this.config.remove_shortcut_at(action, sc_idx);
                                                                    let _ = this.config.save();
                                                                    cx.notify();
                                                                }))
                                                                .child(icon_close(t.text_faint, 9.5)),
                                                        )
                                                        .into_any_element()
                                                }
                                            }))
                                            // "+ Add shortcut" button (supports multiple shortcuts per action!)
                                            .child(if rec_this == Some(None) {
                                                div()
                                                    .id(SharedString::from(format!("add-bind-{}", action.id())))
                                                    .px(px(7.0))
                                                    .py(px(3.0))
                                                    .rounded(px(6.0))
                                                    .bg(rgb(t.accent))
                                                    .text_size(px(11.0))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(rgb(0xFFFFFF))
                                                    .child(lang.pick("Press new keys…", "请按新快捷键…"))
                                                    .into_any_element()
                                            } else {
                                                let has_any = !shortcuts.is_empty();
                                                div()
                                                    .id(SharedString::from(format!("add-bind-{}", action.id())))
                                                    .h(px(22.0))
                                                    .px(px(if has_any { 5.0 } else { 7.0 }))
                                                    .rounded(px(6.0))
                                                    .flex()
                                                    .items_center()
                                                    .justify_center()
                                                    .gap(px(3.0))
                                                    .cursor_pointer()
                                                    .when(has_any, |el| {
                                                        el.opacity(0.0)
                                                            .group_hover(row_group.clone(), |s| s.opacity(1.0))
                                                    })
                                                    .when(!has_any, |el| {
                                                        el.opacity(0.65)
                                                            .group_hover(row_group.clone(), |s| s.opacity(1.0))
                                                    })
                                                    .hover(move |s| s.bg(rgb(t.pane_bg)).border_1().border_color(rgb(t.accent)))
                                                    .tooltip(hover_tooltip(
                                                        lang.pick("Add shortcut", "添加快捷键"),
                                                        None,
                                                        t,
                                                    ))
                                                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        cx.stop_propagation();
                                                        this.shortcut_conflict = None;
                                                        this.recording_shortcut = Some((action, None));
                                                        this.action_selected_idx = idx;
                                                        cx.notify();
                                                    }))
                                                    .child(icon_plus(t.text_dim, 11.0))
                                                    .when(!has_any, |el| {
                                                        el.child(
                                                            div()
                                                                .text_size(px(10.5))
                                                                .text_color(rgb(t.text_faint))
                                                                .child(lang.pick("Add", "添加")),
                                                        )
                                                    })
                                                    .into_any_element()
                                            }),
                                    )
                            }))
                            .children(shell_action_rows),
                    )
                    // Footer with multi-shortcut editing hint + Reset defaults
                    .child(
                        div()
                            .h(px(36.0))
                            .px(px(14.0))
                            .border_t_1()
                            .border_color(rgb(t.border_subtle))
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(rgb(t.text_faint))
                                    .child(if recording.is_some() {
                                        lang.pick("Press key combo · ⌫ Remove · Esc Cancel", "按下组合键 · ⌫ 删除 · Esc 取消")
                                    } else {
                                        lang.pick("Click keycap to edit · × Remove · + Add multiple · ↵ Run", "点击修改 · × 取消 · + 添加多个快捷键 · ↵ 执行")
                                    }),
                            )
                            .child(
                                div()
                                    .id("reset-shortcuts")
                                    .px(px(8.0))
                                    .py(px(3.0))
                                    .rounded(px(6.0))
                                    .text_size(px(11.0))
                                    .text_color(rgb(t.text_dim))
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(rgb(t.sidebar_hover)).text_color(rgb(t.text)))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.config.keybindings.clear();
                                        this.recording_shortcut = None;
                                        this.shortcut_conflict = None;
                                        let _ = this.config.save();
                                        cx.notify();
                                    }))
                                    .child(lang.pick("Reset shortcuts", "恢复默认快捷键")),
                            ),
                    )
                    .with_animation(
                        "action-menu-in",
                        Animation::new(Duration::from_millis(150)).with_easing(ease_out_quint()),
                        |el, d| el.mt(px(-10.0 * (1.0 - d))).opacity(d),
                    ),
            )
    }

    fn render_about_modal(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.theme;
        let lang = self.lang();
        let platform_label = format!("{} · {}", std::env::consts::OS, std::env::consts::ARCH);
        let update_btn_label = match &self.update_status {
            UpdateStatus::Available(rel) => format!(
                "{} v{}",
                lang.pick("Update", "更新至"),
                rel.version
            ),
            _ => lang.pick("Check for Updates", "检查更新").to_string(),
        };

        div()
            .id("about-backdrop")
            .absolute()
            .inset_0()
            .bg(rgba(if t.dark { 0x00000072 } else { 0x00000038 }))
            .flex()
            .items_center()
            .justify_center()
            .occlude()
            .on_scroll(|_, _, cx| cx.stop_propagation())
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.about_open = false;
                    cx.notify();
                }),
            )
            .child(
                div()
                    .id("about-card")
                    .w(px(340.0))
                    .p(px(24.0))
                    .rounded(px(14.0))
                    .bg(rgb(t.pane_bg))
                    .border_1()
                    .border_color(rgb(t.border))
                    .shadow_lg()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(10.0))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(retty_dino_icon(56.0))
                    .child(
                        div()
                            .text_size(px(19.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(t.text))
                            .child("Retty"),
                    )
                    .child(
                        div()
                            .px(px(9.0))
                            .py(px(2.5))
                            .rounded(px(999.0))
                            .bg(rgb(t.sidebar_hover))
                            .text_size(px(11.5))
                            .text_color(rgb(t.text_dim))
                            .child(format!("v{CURRENT_VERSION}  ·  {platform_label}")),
                    )
                    .child(
                        div()
                            .mt(px(2.0))
                            .text_center()
                            .text_size(px(12.5))
                            .line_height(px(18.0))
                            .text_color(rgb(t.text_dim))
                            .child(lang.pick(
                                "Cross-platform Rex & herdr-core terminal client built with Rust, GPUI, and libghostty-vt.",
                                "基于 Rust、GPUI 与 libghostty-vt 构建的跨平台 Rex / herdr-core 终端客户端。",
                            )),
                    )
                    .child(
                        div()
                            .id("about-github-link")
                            .px(px(10.0))
                            .py(px(4.5))
                            .rounded(px(7.0))
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .cursor_pointer()
                            .text_size(px(11.5))
                            .text_color(rgb(t.accent))
                            .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                            .tooltip(hover_tooltip(
                                lang.pick("Open on GitHub", "在 GitHub 中打开"),
                                None,
                                t,
                            ))
                            .on_click(|_, _, cx| {
                                cx.open_url("https://github.com/qiudaomao/Retty");
                            })
                            .child(rex_tinted_glyph("github", 13.5, t.accent))
                            .child("github.com/qiudaomao/Retty"),
                    )
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .items_center()
                            .justify_center()
                            .gap(px(8.0))
                            .mt(px(8.0))
                            .child(
                                div()
                                    .id("about-check-updates")
                                    .px(px(12.0))
                                    .py(px(6.5))
                                    .rounded(px(8.0))
                                    .bg(rgb(t.accent))
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(0xFFFFFF))
                                    .cursor_pointer()
                                    .hover(|s| s.opacity(0.9))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.open_check_for_updates(window, cx);
                                    }))
                                    .child(update_btn_label),
                            )
                            .child(
                                div()
                                    .id("about-close-btn")
                                    .px(px(12.0))
                                    .py(px(6.5))
                                    .rounded(px(8.0))
                                    .bg(rgb(t.sidebar_hover))
                                    .border_1()
                                    .border_color(rgb(t.border_subtle))
                                    .text_size(px(12.0))
                                    .text_color(rgb(t.text))
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(rgb(t.sidebar_active)))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.about_open = false;
                                        cx.notify();
                                    }))
                                    .child(lang.pick("Close", "关闭")),
                            ),
                    ),
            )
    }

    fn render_context_menu(
        &self,
        menu: ContextMenuState,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let t = self.theme;
        let lang = self.lang();
        let vp = window.viewport_size();
        let menu_w = match &menu.kind {
            ContextMenuKind::AppMenu => 204.0f32,
            _ => 186.0f32,
        };
        let est_h = match &menu.kind {
            ContextMenuKind::Pane { .. } => 210.0f32,
            ContextMenuKind::AppMenu => 154.0f32,
            ContextMenuKind::Session { git_repo, .. } => if git_repo.is_some() { 156.0f32 } else { 124.0f32 },
            ContextMenuKind::Worktree { is_main, .. } => if *is_main { 114.0f32 } else { 152.0f32 },
            _ => 84.0f32,
        };
        let x = f32::from(menu.position.x)
            .min((f32::from(vp.width) - menu_w - 8.0).max(8.0))
            .max(8.0);
        let y = f32::from(menu.position.y)
            .min((f32::from(vp.height) - est_h - 8.0).max(8.0))
            .max(8.0);

        let ctx_item = |id: &'static str,
                        label: &'static str,
                        danger: bool,
                        t: Theme,
                        on_click: Box<dyn Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App)>| {
            div()
                .id(id)
                .w_full()
                .px(px(10.0))
                .py(px(6.5))
                .rounded(px(7.0))
                .cursor_pointer()
                .text_size(px(12.5))
                .text_color(rgb(if danger { t.error } else { t.text }))
                .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(move |ev, w, cx| {
                    cx.stop_propagation();
                    on_click(ev, w, cx);
                })
                .child(label)
        };

        let items: Vec<AnyElement> = match menu.kind {
            ContextMenuKind::AppMenu => {
                let sc_settings = self.shortcut_hint(AppAction::OpenSettings);
                let has_update = matches!(self.update_status, UpdateStatus::Available(_));
                let sep = || {
                    div()
                        .w_full()
                        .h(px(1.0))
                        .my(px(3.0))
                        .bg(rgb(t.border_subtle))
                        .into_any_element()
                };
                vec![
                    ctx_item(
                        "ctx-app-about",
                        lang.pick("About Retty", "关于 Retty"),
                        false,
                        t,
                        Box::new(cx.listener(|this, _, _, cx| {
                            this.open_about_modal(cx);
                        })),
                    )
                    .into_any_element(),
                    div()
                        .id("ctx-app-check-update")
                        .w_full()
                        .px(px(10.0))
                        .py(px(6.5))
                        .rounded(px(7.0))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .justify_between()
                        .text_size(px(12.5))
                        .text_color(rgb(t.text))
                        .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(|this, _, window, cx| {
                            cx.stop_propagation();
                            this.open_check_for_updates(window, cx);
                        }))
                        .child(lang.pick("Check for Updates…", "检查更新…"))
                        .when(has_update, |el| {
                            el.child(
                                div()
                                    .w(px(6.5))
                                    .h(px(6.5))
                                    .rounded(px(999.0))
                                    .bg(rgb(t.accent)),
                            )
                        })
                        .into_any_element(),
                    sep(),
                    div()
                        .id("ctx-app-settings")
                        .w_full()
                        .px(px(10.0))
                        .py(px(6.5))
                        .rounded(px(7.0))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .justify_between()
                        .text_size(px(12.5))
                        .text_color(rgb(t.text))
                        .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(|this, _, window, cx| {
                            cx.stop_propagation();
                            this.context_menu = None;
                            this.open_settings(SettingsTab::General, window, cx);
                        }))
                        .child(lang.pick("Settings…", "设置…"))
                        .when_some(sc_settings, |el, hint| {
                            el.child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(rgb(t.text_dim))
                                    .child(hint),
                            )
                        })
                        .into_any_element(),
                    sep(),
                    div()
                        .id("ctx-app-quit")
                        .w_full()
                        .px(px(10.0))
                        .py(px(6.5))
                        .rounded(px(7.0))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .justify_between()
                        .text_size(px(12.5))
                        .text_color(rgb(t.error))
                        .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(|this, _, _, cx| {
                            cx.stop_propagation();
                            this.context_menu = None;
                            cx.quit();
                        }))
                        .child(lang.pick("Quit Retty", "退出 Retty"))
                        .child(
                            div()
                                .text_size(px(11.0))
                                .text_color(rgb(t.text_dim))
                                .child("Alt+F4"),
                        )
                        .into_any_element(),
                ]
            }
            ContextMenuKind::Session {
                host_id,
                session_id,
                current_label,
                git_repo,
            } => {
                let hid_r = host_id.clone();
                let sid_r = session_id.clone();
                let hid_n = host_id.clone();
                let sid_n = session_id.clone();
                let mut rows = vec![
                    ctx_item(
                        "ctx-rename-sess",
                        lang.pick("Rename Session…", "重命名会话…"),
                        false,
                        t,
                        Box::new(cx.listener(move |this, _, window, cx| {
                            this.open_rename_dialog(
                                RenameTarget::Session {
                                    host_id: hid_r.clone(),
                                    session_id: sid_r.clone(),
                                },
                                current_label.clone(),
                                window,
                                cx,
                            );
                        })),
                    )
                    .into_any_element(),
                    ctx_item(
                        "ctx-sess-new-tab",
                        lang.pick("New Tab", "新建标签页"),
                        false,
                        t,
                        Box::new(cx.listener(move |this, _, _, cx| {
                            this.context_menu = None;
                            let shell = this.default_shell_for_host(&hid_n);
                            this.pending_focus_new_window = Some((hid_n.clone(), sid_n.clone()));
                            this.backend.send(HostCommand::NewWindow {
                                host_id: hid_n.clone(),
                                session_id: sid_n.clone(),
                                anchor_block_id: this.focused_block_id.clone(),
                                shell,
                            });
                            cx.notify();
                        })),
                    )
                    .into_any_element(),
                ];
                if let Some((repo_root, repo_name)) = git_repo {
                    let hid_wt = host_id.clone();
                    let sid_wt = session_id.clone();
                    rows.push(
                        ctx_item(
                            "ctx-sess-new-wt",
                            lang.pick("New Worktree…", "新建 Worktree…"),
                            false,
                            t,
                            Box::new(cx.listener(move |this, _, window, cx| {
                                this.open_create_worktree_modal(
                                    hid_wt.clone(),
                                    sid_wt.clone(),
                                    repo_root.clone(),
                                    repo_name.clone(),
                                    window,
                                    cx,
                                );
                            })),
                        )
                        .into_any_element(),
                    );
                }
                rows.push(
                    div()
                        .w_full()
                        .h(px(1.0))
                        .my(px(3.0))
                        .bg(rgb(t.border_subtle))
                        .into_any_element(),
                );
                rows.push(
                    ctx_item(
                        "ctx-close-sess",
                        lang.pick("Close Session", "关闭会话"),
                        true,
                        t,
                        Box::new(cx.listener(move |this, _, _, cx| {
                            this.context_menu = None;
                            this.backend.send(HostCommand::CloseSession {
                                host_id: host_id.clone(),
                                session_id: session_id.clone(),
                            });
                            cx.notify();
                        })),
                    )
                    .into_any_element(),
                );
                rows
            }
            ContextMenuKind::Worktree {
                host_id,
                session_id,
                repo_root,
                repo_name,
                worktree_path,
                dir_name,
                branch,
                is_main,
                tab_count,
            } => {
                let hid_open = host_id.clone();
                let sid_open = session_id.clone();
                let path_open = worktree_path.clone();
                let hid_new = host_id.clone();
                let sid_new = session_id.clone();
                let root_new = repo_root.clone();
                let name_new = repo_name.clone();
                let hid_ref = host_id.clone();
                let root_ref = repo_root.clone();
                let mut rows = vec![
                    ctx_item(
                        "ctx-wt-open-tab",
                        lang.pick("New Tab in Worktree", "在此 Worktree 新建标签页"),
                        false,
                        t,
                        Box::new(cx.listener(move |this, _, _, cx| {
                            this.context_menu = None;
                            this.select_session(hid_open.clone(), sid_open.clone(), cx);
                            this.pending_focus_new_window = Some((hid_open.clone(), sid_open.clone()));
                            let shell = this.default_shell_for_host(&hid_open);
                            this.backend.send(HostCommand::NewWindowAtCwd {
                                host_id: hid_open.clone(),
                                session_id: sid_open.clone(),
                                cwd: path_open.clone(),
                                shell,
                            });
                            cx.notify();
                        })),
                    )
                    .into_any_element(),
                    ctx_item(
                        "ctx-wt-create",
                        lang.pick("New Worktree…", "新建 Worktree…"),
                        false,
                        t,
                        Box::new(cx.listener(move |this, _, window, cx| {
                            this.open_create_worktree_modal(
                                hid_new.clone(),
                                sid_new.clone(),
                                root_new.clone(),
                                name_new.clone(),
                                window,
                                cx,
                            );
                        })),
                    )
                    .into_any_element(),
                    ctx_item(
                        "ctx-wt-refresh",
                        lang.pick("Refresh Worktrees", "刷新 Worktree"),
                        false,
                        t,
                        Box::new(cx.listener(move |this, _, _, cx| {
                            this.context_menu = None;
                            this.backend.send(HostCommand::RefreshWorktrees {
                                host_id: hid_ref.clone(),
                                cwd: root_ref.clone(),
                            });
                            cx.notify();
                        })),
                    )
                    .into_any_element(),
                ];
                if !is_main {
                    rows.push(
                        div()
                            .w_full()
                            .h(px(1.0))
                            .my(px(3.0))
                            .bg(rgb(t.border_subtle))
                            .into_any_element(),
                    );
                    rows.push(
                        ctx_item(
                            "ctx-wt-delete",
                            lang.pick("Delete Worktree…", "删除 Worktree…"),
                            true,
                            t,
                            Box::new(cx.listener(move |this, _, _, cx| {
                                this.open_delete_worktree_modal(
                                    host_id.clone(),
                                    session_id.clone(),
                                    repo_root.clone(),
                                    worktree_path.clone(),
                                    dir_name.clone(),
                                    branch.clone(),
                                    tab_count,
                                    cx,
                                );
                            })),
                        )
                        .into_any_element(),
                    );
                }
                rows
            }
            ContextMenuKind::Tab {
                host_id,
                session_id,
                window_id,
                current_label,
                title,
                program,
            } => {
                let hid_r = host_id.clone();
                let sid_r = session_id.clone();
                let wid_r = window_id.clone();
                vec![
                    ctx_item(
                        "ctx-rename-tab",
                        lang.pick("Rename Tab…", "重命名标签页…"),
                        false,
                        t,
                        Box::new(cx.listener(move |this, _, window, cx| {
                            this.open_rename_dialog(
                                RenameTarget::Window {
                                    host_id: hid_r.clone(),
                                    session_id: sid_r.clone(),
                                    window_id: wid_r.clone(),
                                },
                                current_label.clone(),
                                window,
                                cx,
                            );
                        })),
                    )
                    .into_any_element(),
                    ctx_item(
                        "ctx-close-tab",
                        lang.pick("Close Tab", "关闭标签页"),
                        true,
                        t,
                        Box::new(cx.listener(move |this, _, _, cx| {
                            this.context_menu = None;
                            this.close_window_animated(
                                host_id.clone(),
                                session_id.clone(),
                                window_id.clone(),
                                title.clone(),
                                program.clone(),
                                cx,
                            );
                        })),
                    )
                    .into_any_element(),
                ]
            }
            ContextMenuKind::Pane {
                host_id,
                session_id,
                window_id,
                block_id,
                current_label,
                is_floating,
                can_float,
                anchor_tiled_block_id,
            } => {
                let hid_r = host_id.clone();
                let sid_r = session_id.clone();
                let bid_r = block_id.clone();
                let hid_f = host_id.clone();
                let sid_f = session_id.clone();
                let wid_f = window_id.clone();
                let bid_f = block_id.clone();
                let hid_sh = host_id.clone();
                let sid_sh = session_id.clone();
                let bid_sh = block_id.clone();
                let hid_sv = host_id.clone();
                let sid_sv = session_id.clone();
                let bid_sv = block_id.clone();
                let hid_clr = host_id.clone();
                let sid_clr = session_id.clone();
                let bid_clr = block_id.clone();
                let mut pane_items = vec![
                    ctx_item(
                        "ctx-rename-pane",
                        lang.pick("Rename Pane…", "重命名窗格…"),
                        false,
                        t,
                        Box::new(cx.listener(move |this, _, window, cx| {
                            this.open_rename_dialog(
                                RenameTarget::Block {
                                    host_id: hid_r.clone(),
                                    session_id: sid_r.clone(),
                                    block_id: bid_r.clone(),
                                },
                                current_label.clone(),
                                window,
                                cx,
                            );
                        })),
                    )
                    .into_any_element(),
                ];
                if can_float {
                    pane_items.push(
                        ctx_item(
                            "ctx-float-pane",
                            if is_floating {
                                lang.pick("Dock to Tiled Layout", "停靠到平铺布局")
                            } else {
                                lang.pick("Float Pane", "悬浮窗格")
                            },
                            false,
                            t,
                            Box::new(cx.listener(move |this, _, _, cx| {
                                this.context_menu = None;
                                if is_floating {
                                    this.backend.send(HostCommand::UnfloatBlock {
                                        host_id: hid_f.clone(),
                                        session_id: sid_f.clone(),
                                        block_id: bid_f.clone(),
                                        anchor_tiled_block_id: anchor_tiled_block_id.clone(),
                                    });
                                } else {
                                    this.backend.send(HostCommand::FloatBlock {
                                        host_id: hid_f.clone(),
                                        session_id: sid_f.clone(),
                                        window_id: Some(wid_f.clone()),
                                        block_id: bid_f.clone(),
                                    });
                                }
                                cx.notify();
                            })),
                        )
                        .into_any_element(),
                    );
                }
                pane_items.extend([
                    ctx_item(
                        "ctx-split-h",
                        lang.pick("Split Pane Right", "向右分屏"),
                        false,
                        t,
                        Box::new(cx.listener(move |this, _, _, cx| {
                            this.context_menu = None;
                            let shell = this.default_shell_for_host(&hid_sh);
                            this.pending_focus_new_block = Some((hid_sh.clone(), sid_sh.clone()));
                            this.backend.send(HostCommand::SplitBlock {
                                host_id: hid_sh.clone(),
                                session_id: sid_sh.clone(),
                                anchor_block_id: bid_sh.clone(),
                                direction: "horizontal".into(),
                                shell,
                            });
                            cx.notify();
                        })),
                    )
                    .into_any_element(),
                    ctx_item(
                        "ctx-split-v",
                        lang.pick("Split Pane Down", "向下分屏"),
                        false,
                        t,
                        Box::new(cx.listener(move |this, _, _, cx| {
                            this.context_menu = None;
                            let shell = this.default_shell_for_host(&hid_sv);
                            this.pending_focus_new_block = Some((hid_sv.clone(), sid_sv.clone()));
                            this.backend.send(HostCommand::SplitBlock {
                                host_id: hid_sv.clone(),
                                session_id: sid_sv.clone(),
                                anchor_block_id: bid_sv.clone(),
                                direction: "vertical".into(),
                                shell,
                            });
                            cx.notify();
                        })),
                    )
                    .into_any_element(),
                    ctx_item(
                        "ctx-clear-pane",
                        lang.pick("Clear Terminal", "清除终端"),
                        false,
                        t,
                        Box::new(cx.listener(move |this, _, _, cx| {
                            this.context_menu = None;
                            this.backend.send(HostCommand::ClearBlock {
                                host_id: hid_clr.clone(),
                                session_id: sid_clr.clone(),
                                block_id: bid_clr.clone(),
                            });
                            cx.notify();
                        })),
                    )
                    .into_any_element(),
                    ctx_item(
                        "ctx-close-pane",
                        lang.pick("Close Pane", "关闭窗格"),
                        true,
                        t,
                        Box::new(cx.listener(move |this, _, _, cx| {
                            this.context_menu = None;
                            this.close_block_animated(
                                host_id.clone(),
                                session_id.clone(),
                                block_id.clone(),
                                cx,
                            );
                        })),
                    )
                    .into_any_element(),
                ]);
                pane_items
            }
        };

        div()
            .id("context-menu-backdrop")
            .absolute()
            .inset_0()
            .occlude()
            .on_scroll(|_, _, cx| cx.stop_propagation())
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.context_menu = None;
                    cx.notify();
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, _, _, cx| {
                    this.context_menu = None;
                    cx.notify();
                }),
            )
            .child(
                div()
                    .id("context-menu-card")
                    .absolute()
                    .left(px(x))
                    .top(px(y))
                    .w(px(menu_w))
                    .p(px(5.0))
                    .rounded(px(11.0))
                    .bg(rgb(t.sidebar_bg))
                    .border_1()
                    .border_color(rgb(t.border))
                    .shadow_lg()
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                    .children(items),
            )
    }

    fn render_rename_dialog(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.theme;
        let lang = self.lang();
        let Some(ref dlg) = self.rename_dialog else {
            return div().id("rename-empty").into_any_element();
        };
        let title = match &dlg.target {
            RenameTarget::Session { .. } => lang.pick("Rename Session", "重命名会话"),
            RenameTarget::Window { .. } => lang.pick("Rename Tab", "重命名标签页"),
            RenameTarget::Block { .. } => lang.pick("Rename Pane", "重命名窗格"),
        };
        let target_save = dlg.target.clone();
        let input_entity = dlg.input.clone();
        let input_for_save = dlg.input.clone();

        div()
            .id("rename-backdrop")
            .absolute()
            .inset_0()
            .bg(rgba(0x00000055))
            .occlude()
            .on_scroll(|_, _, cx| cx.stop_propagation())
            .flex()
            .items_center()
            .justify_center()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.rename_dialog = None;
                    cx.notify();
                }),
            )
            .child(
                div()
                    .id("rename-modal-card")
                    .w(px(360.0))
                    .p(px(18.0))
                    .rounded(px(14.0))
                    .bg(rgb(t.sidebar_bg))
                    .border_1()
                    .border_color(rgb(t.border))
                    .shadow_lg()
                    .flex()
                    .flex_col()
                    .gap(px(12.0))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        div()
                            .text_size(px(14.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(t.text))
                            .child(title),
                    )
                    .child(input_entity)
                    .child(
                        div()
                            .text_size(px(11.0))
                            .text_color(rgb(t.text_faint))
                            .child(lang.pick(
                                "Press Enter to save · Esc to cancel · Leave empty to reset",
                                "按回车保存 · Esc 取消 · 留空恢复默认名称",
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_end()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .id("rename-cancel-btn")
                                    .px(px(12.0))
                                    .py(px(6.0))
                                    .rounded(px(8.0))
                                    .bg(rgb(t.sidebar_hover))
                                    .text_size(px(12.0))
                                    .text_color(rgb(t.text_dim))
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(rgb(t.sidebar_active)).text_color(rgb(t.text)))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.rename_dialog = None;
                                        cx.notify();
                                    }))
                                    .child(lang.pick("Cancel", "取消")),
                            )
                            .child(
                                div()
                                    .id("rename-save-btn")
                                    .px(px(14.0))
                                    .py(px(6.0))
                                    .rounded(px(8.0))
                                    .bg(rgb(t.accent))
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(0xFFFFFF))
                                    .cursor_pointer()
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        let val = input_for_save.read(cx).text.clone();
                                        this.commit_rename(target_save.clone(), val, cx);
                                    }))
                                    .child(lang.pick("Save", "保存")),
                            ),
                    ),
            )
            .into_any_element()
    }

    fn render_worktree_modal(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.theme;
        let lang = self.lang();
        let Some(ref modal) = self.worktree_modal else {
            return div().into_any_element();
        };

        let checkbox_row = |id: &'static str,
                            checked: bool,
                            label: String,
                            t: Theme,
                            on_toggle: Box<dyn Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App)>| {
            div()
                .id(id)
                .flex()
                .items_center()
                .gap(px(8.0))
                .cursor_pointer()
                .on_click(move |ev, w, cx| {
                    cx.stop_propagation();
                    on_toggle(ev, w, cx);
                })
                .child(
                    div()
                        .w(px(15.0))
                        .h(px(15.0))
                        .rounded(px(4.0))
                        .border_1()
                        .border_color(rgb(if checked { t.accent } else { t.border }))
                        .when(checked, |el| el.bg(rgb(t.accent)))
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(10.0))
                        .text_color(rgb(0xFFFFFF))
                        .child(if checked { "✓" } else { "" }),
                )
                .child(
                    div()
                        .text_size(px(12.0))
                        .text_color(rgb(t.text_dim))
                        .child(label),
                )
        };

        let card: AnyElement = match modal {
            WorktreeModalState::Create {
                repo_root,
                repo_name,
                branch_input,
                path_input,
                open_in_new_tab,
                submitting,
                error,
                ..
            } => {
                let submitting = *submitting;
                let open_in_new_tab = *open_in_new_tab;
                div()
                    .w(px(420.0))
                    .p(px(18.0))
                    .rounded(px(14.0))
                    .bg(rgb(t.sidebar_bg))
                    .border_1()
                    .border_color(rgb(t.border))
                    .shadow_lg()
                    .flex()
                    .flex_col()
                    .gap(px(12.0))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .child(
                                div()
                                    .text_size(px(14.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(t.text))
                                    .child(format!(
                                        "{} · {}",
                                        lang.pick("New Git Worktree", "新建 Git Worktree"),
                                        repo_name
                                    )),
                            )
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(rgb(t.text_faint))
                                    .truncate()
                                    .child(repo_root.clone()),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(5.0))
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(t.text_dim))
                                    .child(lang.pick(
                                        "Branch name (new or existing)",
                                        "分支名（新分支或已有分支）",
                                    )),
                            )
                            .child(branch_input.clone()),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(5.0))
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(t.text_dim))
                                    .child(lang.pick("Worktree directory path", "Worktree 目录路径")),
                            )
                            .child(path_input.clone()),
                    )
                    .child(checkbox_row(
                        "wt-create-open-tab",
                        open_in_new_tab,
                        lang.pick("Open a new tab in this worktree", "创建后在新标签页中打开")
                            .to_string(),
                        t,
                        Box::new(cx.listener(|this, _, _, cx| {
                            if let Some(WorktreeModalState::Create {
                                ref mut open_in_new_tab,
                                ..
                            }) = this.worktree_modal
                            {
                                *open_in_new_tab = !*open_in_new_tab;
                                cx.notify();
                            }
                        })),
                    ))
                    .when_some(error.clone(), |el, err| {
                        el.child(
                            div()
                                .p(px(8.0))
                                .rounded(px(7.0))
                                .bg(rgba((t.error << 8) | 0x1E))
                                .border_1()
                                .border_color(rgba((t.error << 8) | 0x66))
                                .text_size(px(11.5))
                                .text_color(rgb(t.error))
                                .child(err),
                        )
                    })
                    .child(
                        div()
                            .flex()
                            .justify_end()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .id("wt-create-cancel")
                                    .px(px(12.0))
                                    .py(px(6.0))
                                    .rounded(px(8.0))
                                    .border_1()
                                    .border_color(rgb(t.border))
                                    .text_size(px(12.0))
                                    .text_color(rgb(t.text_dim))
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.worktree_modal = None;
                                        cx.notify();
                                    }))
                                    .child(lang.pick("Cancel", "取消")),
                            )
                            .child(
                                div()
                                    .id("wt-create-submit")
                                    .px(px(14.0))
                                    .py(px(6.0))
                                    .rounded(px(8.0))
                                    .bg(rgb(t.accent))
                                    .when(submitting, |el| el.opacity(0.6))
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(0xFFFFFF))
                                    .cursor_pointer()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.submit_worktree_modal(cx);
                                    }))
                                    .child(if submitting {
                                        lang.pick("Creating…", "正在创建…")
                                    } else {
                                        lang.pick("Create Worktree", "创建 Worktree")
                                    }),
                            ),
                    )
                    .into_any_element()
            }
            WorktreeModalState::Delete {
                worktree_path,
                dir_name,
                branch,
                tab_count,
                force,
                close_tabs,
                submitting,
                error,
                ..
            } => {
                let submitting = *submitting;
                let force = *force;
                let close_tabs = *close_tabs;
                let tab_count = *tab_count;
                div()
                    .w(px(410.0))
                    .p(px(18.0))
                    .rounded(px(14.0))
                    .bg(rgb(t.sidebar_bg))
                    .border_1()
                    .border_color(rgb(t.border))
                    .shadow_lg()
                    .flex()
                    .flex_col()
                    .gap(px(12.0))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        div()
                            .text_size(px(14.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(t.text))
                            .child(lang.pick("Delete Git Worktree", "删除 Git Worktree")),
                    )
                    .child(
                        div()
                            .p(px(10.0))
                            .rounded(px(8.0))
                            .bg(rgb(t.pane_bg))
                            .border_1()
                            .border_color(rgb(t.border_subtle))
                            .flex()
                            .flex_col()
                            .gap(px(4.0))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.0))
                                    .child(
                                        div()
                                            .text_size(px(12.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(rgb(t.text))
                                            .child(dir_name.clone()),
                                    )
                                    .child(
                                        div()
                                            .px(px(6.0))
                                            .py(px(1.0))
                                            .rounded(px(4.0))
                                            .bg(rgba((t.accent << 8) | 0x22))
                                            .text_size(px(10.5))
                                            .text_color(rgb(t.accent))
                                            .child(format!("⎇ {branch}")),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(rgb(t.text_dim))
                                    .child(worktree_path.clone()),
                            ),
                    )
                    .when(tab_count > 0, |el| {
                        let lbl = match lang {
                            Lang::En => format!("Also close {tab_count} open tab(s) in this worktree"),
                            Lang::Zh => format!("同时关闭该 Worktree 下的 {tab_count} 个已打开标签页"),
                        };
                        el.child(checkbox_row(
                            "wt-del-close-tabs",
                            close_tabs,
                            lbl,
                            t,
                            Box::new(cx.listener(|this, _, _, cx| {
                                if let Some(WorktreeModalState::Delete {
                                    ref mut close_tabs,
                                    ..
                                }) = this.worktree_modal
                                {
                                    *close_tabs = !*close_tabs;
                                    cx.notify();
                                }
                            })),
                        ))
                    })
                    .child(checkbox_row(
                        "wt-del-force",
                        force,
                        lang.pick(
                            "Force remove (--force, discard uncommitted changes)",
                            "强制删除（--force，丢弃未提交的本地修改）",
                        )
                        .to_string(),
                        t,
                        Box::new(cx.listener(|this, _, _, cx| {
                            if let Some(WorktreeModalState::Delete {
                                ref mut force,
                                ..
                            }) = this.worktree_modal
                            {
                                *force = !*force;
                                cx.notify();
                            }
                        })),
                    ))
                    .when_some(error.clone(), |el, err| {
                        el.child(
                            div()
                                .p(px(8.0))
                                .rounded(px(7.0))
                                .bg(rgba((t.error << 8) | 0x1E))
                                .border_1()
                                .border_color(rgba((t.error << 8) | 0x66))
                                .text_size(px(11.5))
                                .text_color(rgb(t.error))
                                .child(err),
                        )
                    })
                    .child(
                        div()
                            .flex()
                            .justify_end()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .id("wt-del-cancel")
                                    .px(px(12.0))
                                    .py(px(6.0))
                                    .rounded(px(8.0))
                                    .border_1()
                                    .border_color(rgb(t.border))
                                    .text_size(px(12.0))
                                    .text_color(rgb(t.text_dim))
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.worktree_modal = None;
                                        cx.notify();
                                    }))
                                    .child(lang.pick("Cancel", "取消")),
                            )
                            .child(
                                div()
                                    .id("wt-del-submit")
                                    .px(px(14.0))
                                    .py(px(6.0))
                                    .rounded(px(8.0))
                                    .bg(rgb(t.error))
                                    .when(submitting, |el| el.opacity(0.6))
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(0xFFFFFF))
                                    .cursor_pointer()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.submit_worktree_modal(cx);
                                    }))
                                    .child(if submitting {
                                        lang.pick("Deleting…", "正在删除…")
                                    } else {
                                        lang.pick("Delete Worktree", "删除 Worktree")
                                    }),
                            ),
                    )
                    .into_any_element()
            }
        };

        div()
            .id("worktree-modal-backdrop")
            .absolute()
            .inset_0()
            .occlude()
            .bg(rgba(0x00000066))
            .flex()
            .items_center()
            .justify_center()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.worktree_modal = None;
                    cx.notify();
                }),
            )
            .child(card)
            .into_any_element()
    }
}

fn settings_nav_item(
    id: &'static str,
    icon: impl IntoElement,
    label: &'static str,
    active: bool,
    t: Theme,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .px(px(10.0))
        .py(px(7.0))
        .rounded(px(9.0))
        .when(active, |el| el.bg(rgb(t.sidebar_active)))
        .when(!active, |el| el.hover(move |s| s.bg(rgb(t.sidebar_hover))))
        .flex()
        .items_center()
        .gap(px(8.0))
        .text_size(px(12.5))
        .font_weight(if active { FontWeight::SEMIBOLD } else { FontWeight::NORMAL })
        .text_color(rgb(if active { t.text } else { t.text_dim }))
        .cursor_pointer()
        .on_click(on_click)
        .child(
            div()
                .w(px(16.0))
                .h(px(16.0))
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .child(icon),
        )
        .child(label)
}

fn pane_icon_btn(
    id: String,
    icon: impl IntoElement,
    tip: &'static str,
    shortcut: Option<String>,
    theme: Theme,
    enabled: bool,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> impl IntoElement {
    div()
        .id(SharedString::from(id))
        .w(px(24.0))
        .h(px(24.0))
        .rounded(px(6.0))
        .flex()
        .items_center()
        .justify_center()
        .tooltip(hover_tooltip(tip, shortcut, theme))
        .when(enabled, |el| {
            el.cursor_pointer()
                .hover(move |s| s.bg(rgb(theme.sidebar_hover)))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(move |ev, w, cx| {
                    cx.stop_propagation();
                    on_click(ev, w, cx);
                })
        })
        .when(!enabled, |el| el.opacity(0.32))
        .child(icon)
}

impl WorkspaceView {
    fn default_shell_for_host(&self, host_id: &str) -> Option<ShellProfile> {
        let prof_id = self.config.host_default_shells.get(host_id)?;
        self.snapshots
            .iter()
            .find(|h| h.config.id == host_id)
            .and_then(|h| h.shell_catalog.find(prof_id))
            .cloned()
    }

    fn render_shell_picker_popover(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.theme;
        let lang = self.lang();
        let is_windows = cfg!(target_os = "windows")
            || (cfg!(target_os = "linux")
                && matches!(window.window_decorations(), gpui::Decorations::Client { .. }));
        let active_host = self
            .selected_host_id
            .as_deref()
            .and_then(|hid| self.snapshots.iter().find(|h| h.config.id == hid))
            .cloned();
        let active_sid = self.selected_session_id.clone();
        let right_offset = if is_windows { 148.0 } else { 44.0 };

        div()
            .id("shell-picker-backdrop")
            .occlude()
            .absolute()
            .inset_0()
            .on_scroll(|_, _, cx| cx.stop_propagation())
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.shell_picker_open = false;
                    cx.notify();
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, _, _, cx| {
                    this.shell_picker_open = false;
                    cx.notify();
                }),
            )
            .child(
                div()
                    .id("shell-picker-card")
                    .absolute()
                    .top(px(44.0))
                    .right(px(right_offset))
                    .w(px(270.0))
                    .max_h(px(380.0))
                    .rounded(px(12.0))
                    .bg(rgb(t.sidebar_bg))
                    .border_1()
                    .border_color(rgb(t.border))
                    .shadow_lg()
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .when_some(active_host, |card, host| {
                        let hid = host.config.id.clone();
                        let hid_ref = hid.clone();
                        let os_tag = match host.shell_catalog.os {
                            RemoteOs::Windows => "Windows",
                            RemoteOs::MacOs => "macOS",
                            RemoteOs::Linux => "Linux",
                            RemoteOs::Unknown => "",
                        };
                        let cur_default = self.config.host_default_shells.get(&hid).cloned();
                        let profiles = host.shell_catalog.profiles.clone();
                        let probed = host.shell_catalog.probed;
                        let hid_srv = hid.clone();
                        let sid_srv = active_sid.clone();
                        let srv_is_default = cur_default.is_none();
                        let hid_clr = hid.clone();

                        card.child(
                            div()
                                .px(px(11.0))
                                .py(px(8.0))
                                .border_b_1()
                                .border_color(rgb(t.border_subtle))
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.0))
                                        .flex()
                                        .items_center()
                                        .gap(px(6.0))
                                        .child(
                                            div()
                                                .text_size(px(11.5))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(rgb(t.text))
                                                .truncate()
                                                .child(lang.pick("New Tab Shell", "新建标签页 Shell")),
                                        )
                                        .when(!os_tag.is_empty(), |row| {
                                            row.child(
                                                div()
                                                    .px(px(5.0))
                                                    .py(px(1.0))
                                                    .rounded(px(4.0))
                                                    .bg(rgb(t.sidebar_hover))
                                                    .text_size(px(9.5))
                                                    .text_color(rgb(t.text_dim))
                                                    .child(os_tag),
                                            )
                                        }),
                                )
                                .child(
                                    div()
                                        .id("shell-picker-refresh")
                                        .w(px(22.0))
                                        .h(px(22.0))
                                        .rounded(px(6.0))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .cursor_pointer()
                                        .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                        .tooltip(hover_tooltip(
                                            lang.pick("Refresh Shells", "刷新可用 Shell"),
                                            None,
                                            t,
                                        ))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.backend.send(HostCommand::RefreshShellProfiles {
                                                host_id: hid_ref.clone(),
                                            });
                                            cx.notify();
                                        }))
                                        .child(icon_refresh(t.text_dim, 12.0)),
                                ),
                        )
                        .child(
                            div()
                                .id("shell-picker-list")
                                .flex_1()
                                .overflow_y_scroll()
                                .p(px(6.0))
                                .flex()
                                .flex_col()
                                .gap(px(2.0))
                                // Server default shell row
                                .child(
                                    div()
                                        .id("shell-opt-default")
                                        .px(px(8.0))
                                        .py(px(6.0))
                                        .rounded(px(7.0))
                                        .cursor_pointer()
                                        .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .gap(px(6.0))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.shell_picker_open = false;
                                            if let Some(ref sid) = sid_srv {
                                                this.pending_focus_new_window =
                                                    Some((hid_srv.clone(), sid.clone()));
                                                this.backend.send(HostCommand::NewWindow {
                                                    host_id: hid_srv.clone(),
                                                    session_id: sid.clone(),
                                                    anchor_block_id: this.focused_block_id.clone(),
                                                    shell: None,
                                                });
                                            }
                                            cx.notify();
                                        }))
                                        .child(
                                            div()
                                                .flex()
                                                .items_center()
                                                .gap(px(7.0))
                                                .child(
                                                    div()
                                                        .w(px(28.0))
                                                        .h(px(18.0))
                                                        .rounded(px(4.0))
                                                        .bg(rgb(t.sidebar_active))
                                                        .flex()
                                                        .items_center()
                                                        .justify_center()
                                                        .text_size(px(9.5))
                                                        .font_weight(FontWeight::MEDIUM)
                                                        .text_color(rgb(t.text_dim))
                                                        .child("auto"),
                                                )
                                                .child(
                                                    div()
                                                        .text_size(px(12.0))
                                                        .text_color(rgb(t.text))
                                                        .child(lang.pick("Host Default", "主机默认")),
                                                ),
                                        )
                                        .child(
                                            div()
                                                .id("shell-pin-default")
                                                .px(px(5.0))
                                                .py(px(1.5))
                                                .rounded(px(4.0))
                                                .bg(if srv_is_default {
                                                    rgba(t.accent_soft)
                                                } else {
                                                    rgba(0x00000000)
                                                })
                                                .text_size(px(10.0))
                                                .text_color(rgb(if srv_is_default {
                                                    t.accent
                                                } else {
                                                    t.text_faint
                                                }))
                                                .cursor_pointer()
                                                .hover(move |s| s.bg(rgb(t.sidebar_active)))
                                                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                                    cx.stop_propagation()
                                                })
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    this.config.host_default_shells.remove(&hid_clr);
                                                    let _ = this.config.save();
                                                    cx.notify();
                                                }))
                                                .child(if srv_is_default {
                                                    lang.pick("Default", "默认")
                                                } else {
                                                    lang.pick("Set", "设为默认")
                                                }),
                                        ),
                                )
                                .children(profiles.iter().enumerate().map(|(idx, prof)| {
                                    let is_def = cur_default.as_deref() == Some(prof.id.as_str());
                                    let hid_p = hid.clone();
                                    let sid_p = active_sid.clone();
                                    let prof_launch = prof.clone();
                                    let hid_pin = hid.clone();
                                    let pid_pin = prof.id.clone();
                                    let tag = prof.short_tag();
                                    let label = prof.label.clone();

                                    div()
                                        .id(SharedString::from(format!("shell-opt-{idx}")))
                                        .px(px(8.0))
                                        .py(px(6.0))
                                        .rounded(px(7.0))
                                        .cursor_pointer()
                                        .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .gap(px(6.0))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.shell_picker_open = false;
                                            if let Some(ref sid) = sid_p {
                                                this.pending_focus_new_window =
                                                    Some((hid_p.clone(), sid.clone()));
                                                this.backend.send(HostCommand::NewWindow {
                                                    host_id: hid_p.clone(),
                                                    session_id: sid.clone(),
                                                    anchor_block_id: this.focused_block_id.clone(),
                                                    shell: Some(prof_launch.clone()),
                                                });
                                            }
                                            cx.notify();
                                        }))
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w(px(0.0))
                                                .flex()
                                                .items_center()
                                                .gap(px(7.0))
                                                .child(
                                                    div()
                                                        .flex_shrink_0()
                                                        .w(px(28.0))
                                                        .h(px(18.0))
                                                        .rounded(px(4.0))
                                                        .bg(rgb(t.sidebar_active))
                                                        .flex()
                                                        .items_center()
                                                        .justify_center()
                                                        .text_size(px(9.5))
                                                        .font_weight(FontWeight::MEDIUM)
                                                        .text_color(rgb(t.accent))
                                                        .child(tag),
                                                )
                                                .child(
                                                    div()
                                                        .flex_1()
                                                        .min_w(px(0.0))
                                                        .text_size(px(12.0))
                                                        .text_color(rgb(t.text))
                                                        .truncate()
                                                        .child(label),
                                                ),
                                        )
                                        .child(
                                            div()
                                                .id(SharedString::from(format!("shell-pin-{idx}")))
                                                .flex_shrink_0()
                                                .px(px(5.0))
                                                .py(px(1.5))
                                                .rounded(px(4.0))
                                                .bg(if is_def {
                                                    rgba(t.accent_soft)
                                                } else {
                                                    rgba(0x00000000)
                                                })
                                                .text_size(px(10.0))
                                                .text_color(rgb(if is_def {
                                                    t.accent
                                                } else {
                                                    t.text_faint
                                                }))
                                                .cursor_pointer()
                                                .hover(move |s| s.bg(rgb(t.sidebar_active)))
                                                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                                    cx.stop_propagation()
                                                })
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    if this
                                                        .config
                                                        .host_default_shells
                                                        .get(&hid_pin)
                                                        .map(String::as_str)
                                                        == Some(pid_pin.as_str())
                                                    {
                                                        this.config.host_default_shells.remove(&hid_pin);
                                                    } else {
                                                        this.config
                                                            .host_default_shells
                                                            .insert(hid_pin.clone(), pid_pin.clone());
                                                    }
                                                    let _ = this.config.save();
                                                    cx.notify();
                                                }))
                                                .child(if is_def {
                                                    lang.pick("Default", "默认")
                                                } else {
                                                    lang.pick("Set", "设为默认")
                                                }),
                                        )
                                }))
                                .when(profiles.is_empty(), |list| {
                                    list.child(
                                        div()
                                            .px(px(8.0))
                                            .py(px(10.0))
                                            .text_size(px(11.0))
                                            .text_color(rgb(t.text_faint))
                                            .child(if probed {
                                                lang.pick(
                                                    "No extra shells detected — click refresh",
                                                    "未检测到其他 Shell，可点击右上角刷新",
                                                )
                                            } else {
                                                lang.pick(
                                                    "Detecting installed shells…",
                                                    "正在探测主机可用 Shell…",
                                                )
                                            }),
                                    )
                                }),
                        )
                    }),
            )
    }

    fn has_blocking_overlay(&self) -> bool {
        self.settings_open.is_some()
            || self.about_open
            || self.add_host_popup.is_some()
            || self.action_menu_open
            || self.waiting_open
            || self.git_popover_open
            || self.shell_picker_open
            || self.context_menu.is_some()
            || self.rename_dialog.is_some()
            || self.worktree_modal.is_some()
            || self.terminal_search.is_some()
    }

    fn is_sidebar_filter_focused(&self, window: &Window, cx: &Context<Self>) -> bool {
        self.sidebar_filter_input.read(cx).focus_handle.is_focused(window)
    }

    fn mark_active_window_seen(&self) {
        let (Some(hid), Some(sid)) = (
            self.selected_host_id.as_deref(),
            self.selected_session_id.as_deref(),
        ) else {
            return;
        };
        let Some(host) = self.snapshots.iter().find(|h| h.config.id == hid) else {
            return;
        };
        let Some(view) = host.views.get(sid) else {
            return;
        };
        let active_wid = self
            .selected_window_id
            .as_deref()
            .or(view.active_window_id.as_deref());
        let active_win = active_wid
            .and_then(|wid| view.windows.iter().find(|w| w.window_id == wid))
            .or_else(|| view.windows.first());
        if let Some(win) = active_win {
            for blk in win.terminal_blocks() {
                self.backend.mark_seen(hid, &blk.block_id);
            }
        }
    }

    fn focus_active_terminal_if_idle(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.has_blocking_overlay() {
            return;
        }
        if !self.pending_terminal_focus && self.is_sidebar_filter_focused(window, cx) {
            return;
        }
        if let (Some(hid), Some(bid)) = (
            self.selected_host_id.as_deref(),
            self.focused_block_id.as_deref(),
        ) {
            if let Some(term) = self
                .terminals
                .get(&(hid.to_string(), bid.to_string()))
                .cloned()
            {
                let handle = term.read(cx).focus_handle.clone();
                if self.pending_terminal_focus || !handle.is_focused(window) {
                    window.focus(&handle, cx);
                }
                self.pending_terminal_focus = false;
            }
        }
    }

    /// Non-interactive titlebar drag spacer: uses `WindowControlArea::Drag` for macOS/Windows
    /// native hit-testing and explicitly triggers `window.start_window_move()` (plus double-click
    /// maximize) on Linux Wayland/X11 where `on_hit_test_window_control` is a no-op, while keeping
    /// keyboard focus on the active terminal pane.
    fn window_drag_spacer(&self, cx: &mut Context<Self>) -> gpui::Div {
        let d = div()
            .flex_1()
            .h_full()
            .window_control_area(WindowControlArea::Drag);
        #[cfg(target_os = "linux")]
        {
            d.on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, ev: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    this.pending_terminal_focus = true;
                    if ev.click_count >= 2 {
                        window.zoom_window();
                    } else {
                        window.start_window_move();
                    }
                    this.focus_active_terminal_if_idle(window, cx);
                }),
            )
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = cx;
            d
        }
    }
}

/// Native Windows 11 Minimize / Maximize-Restore / Close caption controls wired to `WindowControlArea`
/// (enabling Windows 11 Snap Layouts on Maximize hover and native caption hit-testing).
fn render_windows_caption_controls(is_maximized: bool, t: Theme, lang: Lang) -> impl IntoElement {
    div()
        .h_full()
        .flex_shrink_0()
        .flex()
        .items_center()
        .child(
            div()
                .id("win-ctrl-min")
                .w(px(44.0))
                .h_full()
                .flex()
                .items_center()
                .justify_center()
                .window_control_area(WindowControlArea::Min)
                .cursor_pointer()
                .hover(move |s| s.bg(rgb(t.tab_hover_bg)))
                .tooltip(hover_tooltip(lang.pick("Minimize", "最小化"), None, t))
                .on_click(|_, window, _| window.minimize_window())
                .child(icon_win_minimize(t.text_dim)),
        )
        .child(
            div()
                .id("win-ctrl-max")
                .w(px(44.0))
                .h_full()
                .flex()
                .items_center()
                .justify_center()
                .window_control_area(WindowControlArea::Max)
                .cursor_pointer()
                .hover(move |s| s.bg(rgb(t.tab_hover_bg)))
                .tooltip(hover_tooltip(
                    if is_maximized {
                        lang.pick("Restore", "还原")
                    } else {
                        lang.pick("Maximize", "最大化")
                    },
                    None,
                    t,
                ))
                .on_click(|_, window, _| window.zoom_window())
                .child(icon_win_maximize(is_maximized, t.text_dim)),
        )
        .child(
            div()
                .id("win-ctrl-close")
                .group("win-close")
                .w(px(46.0))
                .h_full()
                .flex()
                .items_center()
                .justify_center()
                .window_control_area(WindowControlArea::Close)
                .cursor_pointer()
                .hover(|s| s.bg(rgb(0xE81123)))
                .tooltip(hover_tooltip(lang.pick("Close", "关闭"), None, t))
                .on_click(|_, window, _| window.remove_window())
                .child(icon_win_close(t.text_dim, "win-close")),
        )
}

impl Focusable for WorkspaceView {
    fn focus_handle(&self, _cx: &gpui::App) -> FocusHandle {
        self.root_focus.clone()
    }
}

impl Render for WorkspaceView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.last_window_active = window.is_window_active();
        let t = self.theme;
        let lang = self.lang();
        let is_windows = cfg!(target_os = "windows")
            || (cfg!(target_os = "linux")
                && matches!(window.window_decorations(), gpui::Decorations::Client { .. }));
        let is_maximized = window.is_maximized();
        let is_fullscreen = window.is_fullscreen();
        let active_host = self
            .selected_host_id
            .as_deref()
            .and_then(|hid| self.snapshots.iter().find(|h| h.config.id == hid))
            .cloned();
        let active_session = active_host.as_ref().and_then(|h| {
            self.selected_session_id
                .as_deref()
                .and_then(|sid| h.sessions.iter().find(|s| s.session_id == sid))
                .cloned()
        });

        let right_pane: AnyElement = if let (Some(host), Some(session)) = (active_host, active_session) {
            let view = host.views.get(&session.session_id).cloned();
            let windows = view.as_ref().map(|v| v.windows.clone()).unwrap_or_default();
            let active_win = self
                .selected_window_id
                .as_deref()
                .and_then(|wid| windows.iter().find(|w| w.window_id == wid))
                .or_else(|| windows.first())
                .cloned();

            let tab_bar = self.render_tab_bar(&host, &session, &windows, window, cx);
            let body_bounds_cell = self.workspace_body_bounds.clone();
            let body: AnyElement = if let Some(win) = active_win {
                let pane_count = win.terminal_blocks().len();
                let floating_layers = win.floating_layers();
                let has_floating = !floating_layers.is_empty();

                if let Some(zoomed) = win.zoomed_block_id.as_deref() {
                    self.render_single_pane(&host, &session.session_id, &win, zoomed, None, pane_count, cx)
                        .into_any_element()
                } else {
                    let tiled_el: AnyElement = if let Some(layout) = win.tiled_layout() {
                        self.render_pane_tree(&host, &session.session_id, &win, layout, None, pane_count, cx)
                    } else if has_floating {
                        // All panes in this tab are currently floating — keep a clean subtle backdrop.
                        div()
                            .size_full()
                            .rounded(px(PANE_CORNER_RADIUS))
                            .border_1()
                            .border_color(rgb(t.border_subtle))
                            .into_any_element()
                    } else if let Some(bid) = representative_block(&win, &host.blocks) {
                        self.render_single_pane(&host, &session.session_id, &win, &bid, None, pane_count, cx)
                            .into_any_element()
                    } else {
                        div()
                            .size_full()
                            .rounded(px(PANE_CORNER_RADIUS))
                            .bg(rgb(t.pane_bg))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(13.0))
                            .text_color(rgb(t.text_dim))
                            .child(lang.pick("Empty tab", "空标签页"))
                            .into_any_element()
                    };

                    let mut floating_els: Vec<AnyElement> = Vec::with_capacity(floating_layers.len());
                    for (idx, layer) in floating_layers.iter().enumerate() {
                        let lid = layer
                            .layer_id
                            .clone()
                            .unwrap_or_else(|| format!("float-{idx}"));
                        let bounds = self
                            .floating_drag
                            .as_ref()
                            .filter(|d| {
                                d.host_id == host.config.id
                                    && d.session_id == session.session_id
                                    && d.layer_id == lid
                            })
                            .map(|d| d.live_bounds)
                            .unwrap_or_else(|| layer.normalized_bounds());

                        let layer_content: Option<AnyElement> = if let Some(ref layout) = layer.layout {
                            Some(self.render_pane_tree(
                                &host,
                                &session.session_id,
                                &win,
                                layout,
                                Some((&lid, bounds)),
                                pane_count,
                                cx,
                            ))
                        } else {
                            layer.blocks.first().map(|b| {
                                self.render_single_pane(
                                    &host,
                                    &session.session_id,
                                    &win,
                                    &b.block_id,
                                    Some((&lid, bounds)),
                                    pane_count,
                                    cx,
                                )
                                .into_any_element()
                            })
                        };

                        if let Some(content) = layer_content {
                            floating_els.push(
                                div()
                                    .id(SharedString::from(format!("float-layer-{lid}")))
                                    .absolute()
                                    .left(relative(bounds[0] as f32))
                                    .top(relative(bounds[1] as f32))
                                    .w(relative(bounds[2] as f32))
                                    .h(relative(bounds[3] as f32))
                                    .occlude()
                                    .on_scroll(|_, _, cx| cx.stop_propagation())
                                    .child(content)
                                    .into_any_element(),
                            );
                        }
                    }

                    div()
                        .relative()
                        .size_full()
                        .child(
                            canvas(
                                move |bounds, _, _| {
                                    body_bounds_cell.set(bounds);
                                },
                                |_, _, _, _| {},
                            )
                            .absolute()
                            .inset_0()
                            .size_full(),
                        )
                        .child(tiled_el)
                        .children(floating_els)
                        .into_any_element()
                }
            } else {
                div()
                    .size_full()
                    .rounded(px(PANE_CORNER_RADIUS))
                    .bg(rgb(t.pane_bg))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(13.0))
                    .text_color(rgb(t.text_dim))
                    .child(lang.pick("No tabs in this session — press + or ⌘T", "当前会话暂无标签页 — 点击 + 或按 ⌘T 新建"))
                    .into_any_element()
            };

            let zoom_gen = self.zoom_anim_gen;
            let animated_body: AnyElement = if zoom_gen > 0 {
                div()
                    .size_full()
                    .child(body)
                    .with_animation(
                        SharedString::from(format!("pane-zoom-{zoom_gen}")),
                        Animation::new(Duration::from_millis(190)).with_easing(ease_out_quint()),
                        |el, d| el.p(px(12.0 * (1.0 - d))).opacity(0.65 + 0.35 * d),
                    )
                    .into_any_element()
            } else {
                body
            };

            div()
                .flex_1()
                .h_full()
                .flex()
                .flex_col()
                .overflow_hidden()
                .child(tab_bar)
                .child(
                    div()
                        .flex_1()
                        .w_full()
                        .px(px(if cfg!(target_os = "macos") { 8.0 } else { 5.0 }))
                        .pb(px(if cfg!(target_os = "macos") { 8.0 } else { 5.0 }))
                        .pt(px(if cfg!(target_os = "macos") { 5.0 } else { 3.0 }))
                        .child(animated_body),
                )
                .into_any_element()
        } else {
            div()
                .flex_1()
                .h_full()
                .flex()
                .flex_col()
                .when(is_windows, |el| {
                    el.child(
                        div()
                            .h(px(42.0))
                            .w_full()
                            .pl(px(10.0))
                            .flex()
                            .items_center()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.0))
                                    .when(!self.sidebar_open, |row| {
                                        row.child(self.render_dino_menu_button(
                                            "dino-app-menu-empty",
                                            cx,
                                        ))
                                        .child(
                                            div()
                                                .id("sidebar-toggle-empty")
                                                .w(px(26.0))
                                                .h(px(26.0))
                                                .rounded(px(7.0))
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .cursor_pointer()
                                                .hover(move |s| s.bg(rgb(t.tab_hover_bg)))
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.toggle_sidebar(cx)
                                                }))
                                                .child(icon_sidebar(t.text_dim)),
                                        )
                                    }),
                            )
                            .child(self.window_drag_spacer(cx))
                            .child(render_windows_caption_controls(is_maximized, t, lang)),
                    )
                })
                .child(
                    div()
                        .flex_1()
                        .w_full()
                        .p(px(10.0))
                        .when(is_windows, |el| el.pt(px(2.0)))
                        .child(self.render_empty_workspace(cx)),
                )
                .into_any_element()
        };

        let overlay_open = self.has_blocking_overlay();
        if self.was_overlay_open && !overlay_open {
            self.pending_terminal_focus = true;
        }
        self.was_overlay_open = overlay_open;

        if !overlay_open && (self.pending_terminal_focus || window.is_window_active()) {
            self.focus_active_terminal_if_idle(window, cx);
        }

        let active_drag_mode = self.floating_drag.as_ref().map(|d| d.mode);
        let active_split_horiz = self.split_drag.as_ref().map(|d| d.is_horizontal);

        let root_glass_bg = if cfg!(target_os = "macos") {
            if t.dark {
                rgba((t.workspace_bg << 8) | 0xC6)
            } else {
                // Higher frosted milk opacity in macOS Light mode so sidebar/tab text stays crisp
                // even when dark windows or colorful wallpapers sit behind Retty.
                rgba((t.workspace_bg << 8) | 0xDE)
            }
        } else if t.dark {
            rgba((t.workspace_bg << 8) | 0xB8)
        } else {
            rgba((t.workspace_bg << 8) | 0xCC)
        };
        let linux_csd_rounded = cfg!(target_os = "linux")
            && matches!(window.window_decorations(), gpui::Decorations::Client { .. })
            && !is_maximized
            && !is_fullscreen;
        div()
            .id("retty-root")
            .relative()
            .size_full()
            .bg(root_glass_bg)
            .when(linux_csd_rounded, |el| {
                el.rounded(px(16.0))
                    .overflow_hidden()
                    .border_1()
                    .border_color(if t.dark { rgba(0xFFFFFF18) } else { rgba(0x00000018) })
            })
            .track_focus(&self.root_focus)
            .capture_key_down(cx.listener(Self::handle_global_key))
            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, cx| {
                this.handle_floating_mouse_move(ev, cx);
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _: &MouseUpEvent, window, cx| {
                    this.finish_floating_drag(cx);
                    if window.is_window_active() && !this.has_blocking_overlay() {
                        this.focus_active_terminal_if_idle(window, cx);
                    }
                }),
            )
            // Standard macOS / desktop menu bar action handlers
            .on_action(cx.listener(|this, _: &menu::AboutRetty, _, cx| this.open_about_modal(cx)))
            .on_action(cx.listener(|this, _: &menu::CheckForUpdates, w, cx| this.open_check_for_updates(w, cx)))
            .on_action(cx.listener(|this, _: &menu::OpenSettings, w, cx| this.run_action(AppAction::OpenSettings, w, cx)))
            .on_action(cx.listener(|this, _: &menu::OpenActionMenu, w, cx| this.run_action(AppAction::ActionMenu, w, cx)))
            .on_action(cx.listener(|this, _: &menu::ShowWaiting, w, cx| this.run_action(AppAction::ShowWaiting, w, cx)))
            .on_action(cx.listener(|this, _: &menu::ToggleSidebar, w, cx| this.run_action(AppAction::ToggleSidebar, w, cx)))
            .on_action(cx.listener(|this, _: &menu::NewSession, w, cx| this.run_action(AppAction::NewSession, w, cx)))
            .on_action(cx.listener(|this, _: &menu::NewTab, w, cx| this.run_action(AppAction::NewTab, w, cx)))
            .on_action(cx.listener(|this, _: &menu::NewFloatingPane, w, cx| this.run_action(AppAction::NewFloatingPane, w, cx)))
            .on_action(cx.listener(|this, _: &menu::ToggleFloatPane, w, cx| this.run_action(AppAction::ToggleFloatPane, w, cx)))
            .on_action(cx.listener(|this, _: &menu::SplitRight, w, cx| this.run_action(AppAction::SplitRight, w, cx)))
            .on_action(cx.listener(|this, _: &menu::SplitDown, w, cx| this.run_action(AppAction::SplitDown, w, cx)))
            .on_action(cx.listener(|this, _: &menu::ZoomPane, w, cx| this.run_action(AppAction::ZoomPane, w, cx)))
            .on_action(cx.listener(|this, _: &menu::FindInTerminal, w, cx| this.run_action(AppAction::FindInTerminal, w, cx)))
            .on_action(cx.listener(|this, _: &menu::ClearTerminal, w, cx| this.run_action(AppAction::ClearTerminal, w, cx)))
            .on_action(cx.listener(|this, _: &menu::ClosePane, w, cx| this.run_action(AppAction::ClosePane, w, cx)))
            .on_action(cx.listener(|this, _: &menu::CloseTab, w, cx| this.run_action(AppAction::CloseTab, w, cx)))
            .on_action(cx.listener(|this, _: &menu::NextPane, w, cx| this.run_action(AppAction::NextPane, w, cx)))
            .on_action(cx.listener(|this, _: &menu::PrevPane, w, cx| this.run_action(AppAction::PrevPane, w, cx)))
            .on_action(cx.listener(|this, _: &menu::NextTab, w, cx| this.run_action(AppAction::NextTab, w, cx)))
            .on_action(cx.listener(|this, _: &menu::PrevTab, w, cx| this.run_action(AppAction::PrevTab, w, cx)))
            .on_action(cx.listener(|this, _: &menu::FontIncrease, w, cx| this.run_action(AppAction::FontIncrease, w, cx)))
            .on_action(cx.listener(|this, _: &menu::FontDecrease, w, cx| this.run_action(AppAction::FontDecrease, w, cx)))
            .on_action(cx.listener(|this, _: &menu::FontReset, w, cx| this.run_action(AppAction::FontReset, w, cx)))
            .on_action(cx.listener(|_, _: &menu::Minimize, w, _| w.minimize_window()))
            .on_action(cx.listener(|_, _: &menu::ZoomWindow, w, _| w.zoom_window()))
            .on_action(cx.listener(|_, _: &menu::ToggleFullscreen, w, _| w.toggle_fullscreen()))
            .on_action(cx.listener(|this, _: &menu::CopyText, w, cx| {
                if let Some(ref dlg) = this.rename_dialog {
                    let input = dlg.input.clone();
                    input.update(cx, |inp, cx| inp.copy_selected_to_clipboard(cx));
                    return;
                }
                if let Some(WorktreeModalState::Create {
                    ref branch_input,
                    ref path_input,
                    ..
                }) = this.worktree_modal
                {
                    for inp in [branch_input, path_input] {
                        if inp.read(cx).focus_handle.is_focused(w) {
                            let c = inp.clone();
                            c.update(cx, |v, cx| v.copy_selected_to_clipboard(cx));
                            return;
                        }
                    }
                }
                if let Some(ref s) = this.terminal_search {
                    if s.input.read(cx).focus_handle.is_focused(w) {
                        let input = s.input.clone();
                        input.update(cx, |inp, cx| inp.copy_selected_to_clipboard(cx));
                        return;
                    }
                }
                if let Some(input) = this.focused_host_form_input(w, cx) {
                    input.update(cx, |inp, cx| inp.copy_selected_to_clipboard(cx));
                    return;
                }
                if this.update_proxy_input.read(cx).focus_handle.is_focused(w) {
                    let input = this.update_proxy_input.clone();
                    input.update(cx, |inp, cx| inp.copy_selected_to_clipboard(cx));
                    return;
                }
                if this.is_sidebar_filter_focused(w, cx) {
                    let input = this.sidebar_filter_input.clone();
                    input.update(cx, |inp, cx| inp.copy_selected_to_clipboard(cx));
                    return;
                }
                if let (Some(hid), Some(bid)) = (this.selected_host_id.clone(), this.focused_block_id.clone()) {
                    if let Some(term) = this.terminals.get(&(hid, bid)).cloned() {
                        term.update(cx, |tv, cx| tv.copy_to_clipboard(cx));
                    }
                }
            }))
            .on_action(cx.listener(|this, _: &menu::PasteText, w, cx| {
                if let Some(ref dlg) = this.rename_dialog {
                    let input = dlg.input.clone();
                    input.update(cx, |inp, cx| inp.paste_from_clipboard(w, cx));
                    return;
                }
                if let Some(WorktreeModalState::Create {
                    ref branch_input,
                    ref path_input,
                    ..
                }) = this.worktree_modal
                {
                    for inp in [branch_input, path_input] {
                        if inp.read(cx).focus_handle.is_focused(w) {
                            let c = inp.clone();
                            c.update(cx, |v, cx| v.paste_from_clipboard(w, cx));
                            return;
                        }
                    }
                }
                if let Some(ref s) = this.terminal_search {
                    if s.input.read(cx).focus_handle.is_focused(w) {
                        let input = s.input.clone();
                        input.update(cx, |inp, cx| inp.paste_from_clipboard(w, cx));
                        return;
                    }
                }
                if let Some(input) = this.focused_host_form_input(w, cx) {
                    input.update(cx, |inp, cx| inp.paste_from_clipboard(w, cx));
                    return;
                }
                if this.update_proxy_input.read(cx).focus_handle.is_focused(w) {
                    let input = this.update_proxy_input.clone();
                    input.update(cx, |inp, cx| inp.paste_from_clipboard(w, cx));
                    return;
                }
                if this.is_sidebar_filter_focused(w, cx) {
                    let input = this.sidebar_filter_input.clone();
                    input.update(cx, |inp, cx| inp.paste_from_clipboard(w, cx));
                    return;
                }
                if let (Some(hid), Some(bid)) = (this.selected_host_id.clone(), this.focused_block_id.clone()) {
                    if let Some(term) = this.terminals.get(&(hid, bid)).cloned() {
                        term.update(cx, |tv, cx| tv.paste_from_clipboard(cx));
                    }
                }
            }))
            .flex()
            .flex_row()
            .overflow_hidden()
            .child(self.render_sidebar(is_fullscreen, window, cx))
            .child(right_pane)
            .when(self.hovered_pane_wt_menu.is_some(), |el| {
                el.child(self.render_pane_wt_hover_menu(window, cx))
            })
            .when(self.waiting_open, |el| el.child(self.render_waiting_popover(cx)))
            .when(self.git_popover_open, |el| el.child(self.render_git_popover(cx)))
            .when(self.shell_picker_open, |el| {
                el.child(self.render_shell_picker_popover(window, cx))
            })
            .when(self.action_menu_open, |el| el.child(self.render_action_menu(cx)))
            .when_some(self.settings_open, |el, tab| el.child(self.render_settings_modal(tab, cx)))
            .when(self.about_open, |el| el.child(self.render_about_modal(cx)))
            .when_some(self.context_menu.clone(), |el, menu| el.child(self.render_context_menu(menu, window, cx)))
            .when(self.rename_dialog.is_some(), |el| el.child(self.render_rename_dialog(cx)))
            .when(self.worktree_modal.is_some(), |el| el.child(self.render_worktree_modal(cx)))
            // Topmost drag-capture shield for smooth 60fps floating move/resize & split divider drag.
            // Because GPUI's `.occlude()` blocks hitboxes underneath from reporting `is_hovered`,
            // mouse_move / mouse_up / mouse_up_out MUST be bound directly on this topmost shield!
            .when(active_drag_mode.is_some() || active_split_horiz.is_some(), |el| {
                let shield = div()
                    .id("active-drag-shield")
                    .absolute()
                    .inset_0()
                    .occlude()
                    .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, cx| {
                        this.handle_floating_mouse_move(ev, cx);
                    }))
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|this, _: &MouseUpEvent, _, cx| {
                            this.finish_floating_drag(cx);
                        }),
                    )
                    .on_mouse_up_out(
                        MouseButton::Left,
                        cx.listener(|this, _: &MouseUpEvent, _, cx| {
                            this.finish_floating_drag(cx);
                        }),
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.finish_floating_drag(cx);
                        }),
                    );
                let shield = match (active_drag_mode, active_split_horiz) {
                    (Some(FloatingDragMode::Move), _) => shield.cursor_grabbing(),
                    (Some(FloatingDragMode::ResizeE | FloatingDragMode::ResizeW), _) => shield.cursor_ew_resize(),
                    (Some(FloatingDragMode::ResizeS), _) => shield.cursor_ns_resize(),
                    (Some(FloatingDragMode::ResizeSE), _) => shield.cursor_nwse_resize(),
                    (Some(FloatingDragMode::ResizeSW), _) => shield.cursor_nesw_resize(),
                    (None, Some(true)) => shield.cursor_col_resize(),
                    (None, Some(false)) => shield.cursor_row_resize(),
                    (None, None) => shield,
                };
                el.child(shield)
            })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PaneFocusDirection {
    Up,
    Down,
    Left,
    Right,
}

fn collect_layout_leaf_rects(
    node: &LayoutNode,
    bounds: [f64; 4],
    terminal_ids: &HashSet<&str>,
    seen: &mut HashSet<String>,
    out: &mut Vec<(String, [f64; 4])>,
) {
    if let Some(split) = &node.split {
        let ratio = split.ratio.clamp(0.05, 0.95);
        let [x, y, w, h] = bounds;
        let (before_bounds, after_bounds) = if split.direction == "horizontal" {
            let bw = w * ratio;
            ([x, y, bw, h], [x + bw, y, w - bw, h])
        } else {
            let bh = h * ratio;
            ([x, y, w, bh], [x, y + bh, w, h - bh])
        };
        collect_layout_leaf_rects(&split.before, before_bounds, terminal_ids, seen, out);
        collect_layout_leaf_rects(&split.after, after_bounds, terminal_ids, seen, out);
    } else if let Some(bid) = &node.block_id {
        if terminal_ids.contains(bid.as_str()) && seen.insert(bid.clone()) {
            out.push((bid.clone(), bounds));
        }
    }
}

/// Collect every visible terminal pane in `win` alongside its normalized `[x, y, w, h]` rectangle
/// in visual traversal order (tiled split leaves first, then floating panes).
fn collect_window_pane_rects(win: &WindowView) -> Vec<(String, [f64; 4])> {
    let terminal_blocks = win.terminal_blocks();
    let terminal_ids: HashSet<&str> = terminal_blocks
        .iter()
        .map(|b| b.block_id.as_str())
        .collect();
    let mut seen: HashSet<String> = HashSet::new();
    let mut out: Vec<(String, [f64; 4])> = Vec::with_capacity(terminal_blocks.len());

    if let Some(layout) = win.tiled_layout() {
        collect_layout_leaf_rects(layout, [0.0, 0.0, 1.0, 1.0], &terminal_ids, &mut seen, &mut out);
    }
    for layer in win.floating_layers() {
        let bounds = layer.normalized_bounds();
        if let Some(ref layout) = layer.layout {
            collect_layout_leaf_rects(layout, bounds, &terminal_ids, &mut seen, &mut out);
        } else {
            for b in &layer.blocks {
                if b.is_terminal() && seen.insert(b.block_id.clone()) {
                    out.push((b.block_id.clone(), bounds));
                }
            }
        }
    }
    for b in terminal_blocks {
        if seen.insert(b.block_id.clone()) {
            out.push((b.block_id.clone(), [0.0, 0.0, 1.0, 1.0]));
        }
    }
    out
}

/// Cycle to the next (`forward = true`) or previous (`forward = false`) terminal pane in `win`.
fn cycle_window_pane(
    win: &WindowView,
    current_block_id: Option<&str>,
    forward: bool,
) -> Option<String> {
    let panes = collect_window_pane_rects(win);
    if panes.len() <= 1 {
        return None;
    }
    let cur = current_block_id
        .and_then(|bid| panes.iter().position(|(id, _)| id == bid))
        .unwrap_or(0);
    let next = if forward {
        (cur + 1) % panes.len()
    } else {
        (cur + panes.len() - 1) % panes.len()
    };
    Some(panes[next].0.clone())
}

/// Find the closest neighbor pane in `dir` relative to `current_block_id` using computed split
/// geometry (works identically for both Rex and `herdr-core` tiled and floating panes).
fn find_pane_in_direction(
    win: &WindowView,
    current_block_id: &str,
    dir: PaneFocusDirection,
) -> Option<String> {
    let panes = collect_window_pane_rects(win);
    if panes.len() <= 1 {
        return None;
    }
    let (_, cur) = panes.iter().find(|(id, _)| id == current_block_id)?;
    let (cl, ct, cr, cb) = (cur[0], cur[1], cur[0] + cur[2], cur[1] + cur[3]);
    let (cmx, cmy) = (cur[0] + cur[2] * 0.5, cur[1] + cur[3] * 0.5);

    let mut best_aligned: Option<(f64, f64, &str)> = None;
    let mut best_fallback: Option<(f64, &str)> = None;

    for (bid, rect) in &panes {
        if bid == current_block_id {
            continue;
        }
        let (l, t, r, b) = (rect[0], rect[1], rect[0] + rect[2], rect[1] + rect[3]);
        let (mx, my) = (rect[0] + rect[2] * 0.5, rect[1] + rect[3] * 0.5);
        let dx = mx - cmx;
        let dy = my - cmy;

        let (primary_delta, perp_delta, edge_gap, perp_overlap) = match dir {
            PaneFocusDirection::Left => (
                -dx,
                dy.abs(),
                cl - r,
                cb.min(b) - ct.max(t),
            ),
            PaneFocusDirection::Right => (
                dx,
                dy.abs(),
                l - cr,
                cb.min(b) - ct.max(t),
            ),
            PaneFocusDirection::Up => (
                -dy,
                dx.abs(),
                ct - b,
                cr.min(r) - cl.max(l),
            ),
            PaneFocusDirection::Down => (
                dy,
                dx.abs(),
                t - cb,
                cr.min(r) - cl.max(l),
            ),
        };

        // Tier 0: strictly on the requested side with perpendicular band overlap (adjacent split neighbors)
        if edge_gap >= -1e-3 && perp_overlap > 1e-3 {
            let gap = edge_gap.max(0.0);
            let better = match best_aligned {
                None => true,
                Some((bg, bp, _)) => gap + 1e-4 < bg || ((gap - bg).abs() <= 1e-4 && perp_delta < bp),
            };
            if better {
                best_aligned = Some((gap, perp_delta, bid.as_str()));
            }
        } else if primary_delta > 1e-4 && primary_delta >= perp_delta * 0.5 {
            // Tier 1: fallback for floating or non-overlapping diagonal panes in the directional cone
            let dist = (dx * dx + dy * dy).sqrt();
            if best_fallback.is_none_or(|(bd, _)| dist < bd) {
                best_fallback = Some((dist, bid.as_str()));
            }
        }
    }

    best_aligned
        .map(|(_, _, id)| id.to_string())
        .or_else(|| best_fallback.map(|(_, id)| id.to_string()))
}

/// Return true if a terminal pane without an explicit OSC 7501 `program_status` is actively
/// running a non-shell foreground command (e.g. `cargo`, `ssh`, `python`, `vim`, `make`).
/// Idle interactive shells (`zsh`, `bash`, `fish`, `pwsh.exe`, `powershell.exe`, `cmd.exe`, etc.)
/// and exited panes return false.
fn is_running_shell_command(meta: Option<&BlockMeta>, program: &str) -> bool {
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
fn session_matches_filter(host: &HostSnapshot, session: &SessionSummary, query: &str) -> bool {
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
fn normalize_shortcut_query_token(tok: &str) -> String {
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
fn action_matches_query(action: AppAction, config: &AppConfig, lang: Lang, query: &str) -> bool {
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

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{bounds, point, size};

    #[test]
    fn computes_five_pane_drop_zones_accurately() {
        let b = bounds(point(px(100.0), px(100.0)), size(px(400.0), px(200.0)));
        assert_eq!(compute_pane_drop_zone(point(px(300.0), px(200.0)), b), PaneDropZone::Center);
        assert_eq!(compute_pane_drop_zone(point(px(120.0), px(200.0)), b), PaneDropZone::Left);
        assert_eq!(compute_pane_drop_zone(point(px(480.0), px(200.0)), b), PaneDropZone::Right);
        assert_eq!(compute_pane_drop_zone(point(px(300.0), px(115.0)), b), PaneDropZone::Top);
        assert_eq!(compute_pane_drop_zone(point(px(300.0), px(285.0)), b), PaneDropZone::Bottom);
    }

    #[test]
    fn action_search_supports_bilingual_and_shortcut_queries() {
        let mut cfg = AppConfig::default();
        // Bilingual: English query works even when UI language is Chinese!
        assert!(action_matches_query(AppAction::NewTab, &cfg, Lang::Zh, "new tab"));
        assert!(action_matches_query(AppAction::NewTab, &cfg, Lang::Zh, "新建"));
        assert!(action_matches_query(AppAction::ClearTerminal, &cfg, Lang::Zh, "clear"));
        assert!(action_matches_query(AppAction::ClearTerminal, &cfg, Lang::Zh, "清除"));

        // Shortcut query with space ("cmd t" / "alt t") matches accurately without false positives
        cfg.keybindings.insert(AppAction::NewTab.id().into(), vec!["cmd+t".into(), "alt+t".into()]);
        cfg.keybindings.insert(AppAction::ActionMenu.id().into(), vec!["cmd+shift+p".into()]);
        assert!(action_matches_query(AppAction::NewTab, &cfg, Lang::Zh, "cmd t"));
        assert!(action_matches_query(AppAction::NewTab, &cfg, Lang::Zh, "cmd+t"));
        assert!(action_matches_query(AppAction::NewTab, &cfg, Lang::Zh, "alt t"));
        assert!(!action_matches_query(AppAction::ActionMenu, &cfg, Lang::Zh, "cmd t"));
        assert!(action_matches_query(AppAction::ActionMenu, &cfg, Lang::Zh, "cmd shift p"));
        assert!(action_matches_query(AppAction::CopyCurrentPath, &cfg, Lang::Zh, "copy path"));
        assert!(action_matches_query(AppAction::CopyCurrentPath, &cfg, Lang::Zh, "复制当前路径"));
    }

    #[test]
    fn sidebar_session_filter_matches_host_session_program_and_path() {
        let mut cfg = HostConfig::local_default();
        cfg.label = "Linux Box".into();
        let mut snap = HostSnapshot::new(cfg);
        snap.status = ConnStatus::Online;
        snap.sessions = vec![SessionSummary {
            session_id: "s1".into(),
            label: "Retty".into(),
            ..Default::default()
        }];
        snap.blocks.insert(
            "b1".into(),
            BlockMeta {
                title: "claude-code".into(),
                pwd: Some("/home/dev/proj/Retty".into()),
                ..Default::default()
            },
        );
        snap.views.insert(
            "s1".into(),
            crate::rex::protocol::SessionView {
                session_id: Some("s1".into()),
                label: Some("Retty".into()),
                active_window_id: Some("w1".into()),
                windows: vec![WindowView {
                    window_id: "w1".into(),
                    label: Some("Main Tab".into()),
                    focused_block_id: Some("b1".into()),
                    layers: vec![crate::rex::protocol::Layer {
                        blocks: vec![crate::rex::protocol::BlockInfo {
                            block_id: "b1".into(),
                            ..Default::default()
                        }],
                        ..Default::default()
                    }],
                    ..Default::default()
                }],
                ..Default::default()
            },
        );

        let s = &snap.sessions[0];
        assert!(session_matches_filter(&snap, s, ""));
        assert!(session_matches_filter(&snap, s, "retty"));
        assert!(session_matches_filter(&snap, s, "linux retty"));
        assert!(session_matches_filter(&snap, s, "claude"));
        assert!(session_matches_filter(&snap, s, "/home/dev"));
        assert!(!session_matches_filter(&snap, s, "nonexistent"));
    }

    #[test]
    fn cycles_and_focuses_panes_directionally_across_splits() {
        use crate::rex::protocol::{BlockInfo, Layer, LayoutSplit};

        // Layout: [ p1 (left 50%) | p2 (right-top 50%) / p3 (right-bottom 50%) ]
        let leaf = |id: &str| LayoutNode {
            rect: vec![0.0, 0.0, 1.0, 1.0],
            split_id: None,
            block_id: Some(id.into()),
            split: None,
        };
        let right_split = LayoutNode {
            rect: vec![0.0, 0.0, 1.0, 1.0],
            split_id: Some("s-v".into()),
            block_id: None,
            split: Some(LayoutSplit {
                direction: "vertical".into(),
                ratio: 0.5,
                before: Box::new(leaf("p2")),
                after: Box::new(leaf("p3")),
            }),
        };
        let root_split = LayoutNode {
            rect: vec![0.0, 0.0, 1.0, 1.0],
            split_id: Some("s-h".into()),
            block_id: None,
            split: Some(LayoutSplit {
                direction: "horizontal".into(),
                ratio: 0.5,
                before: Box::new(leaf("p1")),
                after: Box::new(right_split),
            }),
        };
        let win = WindowView {
            window_id: "w1".into(),
            label: None,
            focused_block_id: Some("p1".into()),
            zoomed_block_id: None,
            layers: vec![Layer {
                kind: "tiled".into(),
                layout: Some(root_split),
                blocks: vec![
                    BlockInfo { block_id: "p1".into(), ..Default::default() },
                    BlockInfo { block_id: "p2".into(), ..Default::default() },
                    BlockInfo { block_id: "p3".into(), ..Default::default() },
                ],
                ..Default::default()
            }],
        };

        // Cycling forward (Cmd+]) and backward (Cmd+[) wraps around cleanly
        assert_eq!(cycle_window_pane(&win, Some("p1"), true).as_deref(), Some("p2"));
        assert_eq!(cycle_window_pane(&win, Some("p2"), true).as_deref(), Some("p3"));
        assert_eq!(cycle_window_pane(&win, Some("p3"), true).as_deref(), Some("p1"));
        assert_eq!(cycle_window_pane(&win, Some("p1"), false).as_deref(), Some("p3"));
        assert_eq!(cycle_window_pane(&win, Some("p3"), false).as_deref(), Some("p2"));

        // Directional focus
        assert_eq!(find_pane_in_direction(&win, "p2", PaneFocusDirection::Down).as_deref(), Some("p3"));
        assert_eq!(find_pane_in_direction(&win, "p3", PaneFocusDirection::Up).as_deref(), Some("p2"));
        assert_eq!(find_pane_in_direction(&win, "p2", PaneFocusDirection::Left).as_deref(), Some("p1"));
        assert_eq!(find_pane_in_direction(&win, "p3", PaneFocusDirection::Left).as_deref(), Some("p1"));
        assert!(find_pane_in_direction(&win, "p1", PaneFocusDirection::Right).is_some());
        assert_eq!(find_pane_in_direction(&win, "p1", PaneFocusDirection::Left), None);
        assert_eq!(find_pane_in_direction(&win, "p2", PaneFocusDirection::Up), None);
        assert_eq!(find_pane_in_direction(&win, "p3", PaneFocusDirection::Down), None);

        // Shortcut verification: Cmd+[ / Cmd+] map to PrevPane / NextPane without colliding with Cmd+Shift+[ / Cmd+Shift+],
        // and directional focus actions default to empty shortcuts.
        assert_eq!(AppAction::PrevPane.macos_default_shortcuts(), &["cmd+["]);
        assert_eq!(AppAction::NextPane.macos_default_shortcuts(), &["cmd+]"]);
        assert!(AppAction::FocusPaneUp.macos_default_shortcuts().is_empty());
        assert!(AppAction::FocusPaneDown.macos_default_shortcuts().is_empty());
        assert!(AppAction::FocusPaneLeft.macos_default_shortcuts().is_empty());
        assert!(AppAction::FocusPaneRight.macos_default_shortcuts().is_empty());
    }

    #[test]
    fn detects_running_shell_commands_versus_idle_shells() {
        let idle_zsh = BlockMeta {
            process: Some("zsh".into()),
            ..Default::default()
        };
        assert!(!is_running_shell_command(Some(&idle_zsh), "zsh"));
        assert!(!is_running_shell_command(Some(&idle_zsh), "-zsh"));
        assert!(!is_running_shell_command(Some(&idle_zsh), "bash"));
        assert!(!is_running_shell_command(Some(&idle_zsh), "pwsh.exe"));
        assert!(!is_running_shell_command(
            Some(&idle_zsh),
            "\"C:\\Program Files\\PowerShell\\7\\pwsh.exe\" -NoLogo"
        ));
        assert!(!is_running_shell_command(
            Some(&idle_zsh),
            "C:\\Windows\\System32\\WindowsPowerShell\\v1.0\\powershell.exe"
        ));
        assert!(!is_running_shell_command(Some(&idle_zsh), "cmd.exe"));
        assert!(!is_running_shell_command(Some(&idle_zsh), "C:\\Windows\\System32\\cmd.exe"));
        assert!(!is_running_shell_command(Some(&idle_zsh), "pwsh-preview.exe"));
        assert!(!is_running_shell_command(Some(&idle_zsh), "conhost.exe"));

        // Quoted Windows path through `program_name` also resolves cleanly to `"pwsh"`, never running.
        let win_pwsh = BlockMeta {
            argv0: Some("\"C:\\Program Files\\PowerShell\\7\\pwsh.exe\" -NoLogo".into()),
            ..Default::default()
        };
        let win_prog = program_name(Some(&win_pwsh));
        assert_eq!(win_prog, "pwsh");
        assert!(!is_running_shell_command(Some(&win_pwsh), &win_prog));

        let running_cargo = BlockMeta {
            process: Some("cargo".into()),
            ..Default::default()
        };
        assert!(is_running_shell_command(Some(&running_cargo), "cargo"));

        let exited_cargo = BlockMeta {
            process: Some("cargo".into()),
            exited: true,
            ..Default::default()
        };
        assert!(!is_running_shell_command(Some(&exited_cargo), "cargo"));
    }
}
