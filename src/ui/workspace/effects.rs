use super::*;

pub(super) const SIDEBAR_WIDTH: f32 = 244.0;
pub(super) const PANE_CORNER_RADIUS: f32 = if cfg!(target_os = "macos") { 12.0 } else { 8.0 };
pub(super) const PANE_CORNER_ICON_SIZE: f32 = 22.0;
pub(super) const PANE_CORNER_ICON_INSET: f32 = 4.0;
pub(super) const PANE_HEADER_HEIGHT: f32 = 30.0; // midline = 15.0px == 4.0 + 22.0 / 2.0
/// Top-left cutout pocket dimensions around the floating 22×22 pane icon (`4 + 22 + 5px` concentric gap).
pub(super) const PANE_NOTCH_SIZE: f32 = 31.0;
pub(super) const PANE_NOTCH_OUTER_R: f32 = 8.0;
/// Concave fillet radius (`~6.0` icon corner radius + `5.0` air gap = `11.0` exact concentric arc).
pub(super) const PANE_NOTCH_INNER_R: f32 = 11.0;

/// Build a closed vector path for a pane card whose top-left corner curves smoothly around
/// the floating process/agent icon (`[o]`).
///
/// Uses Minkowski-invariant quarter-circle cubic Béziers (`k = 0.55228475`) so positive `inset`
/// yields an exact inner border stroke and negative `inset` yields exact conformal shadow layers
/// with zero kinks or self-intersections.
pub(super) fn build_notched_pane_path(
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
pub(super) fn paint_notched_pane_surface(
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
pub(super) fn sample_rounded_rect_point(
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

pub(super) fn lerp_rgb_u32(a: u32, b: u32, t: f32) -> u32 {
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
pub(super) fn paint_working_icon_comet(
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
pub(super) fn build_rounded_ring_path(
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
pub(super) fn paint_working_icon_breathe(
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

pub(super) fn render_working_icon_effect(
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
