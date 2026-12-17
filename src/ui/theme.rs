#![allow(dead_code)]
use gpui::IntoElement;

pub use retty_core::theme::Theme;

/// Rex official brand program icon card (Claude, Codex, OpenCode, Gemini, Antigravity, Neovim, etc.).
pub fn program_badge(program: &str, theme: &Theme) -> impl IntoElement {
    let plain_bg = if theme.dark { 0x34363A } else { 0xE4E6EB };
    let plain_fg = if theme.dark { 0xE2E5EC } else { 0x3B3F47 };
    crate::ui::glyphs::rex_program_icon(program, 19.0, plain_bg, plain_fg)
}

/// Top-left pane corner icon card nestled in the notched cutout pocket, with optional status badge dot.
pub fn pane_corner_badge(
    program: &str,
    size_px: f32,
    theme: &Theme,
    status_badge: Option<crate::ui::glyphs::IconStatusKind>,
) -> impl IntoElement {
    let plain_bg = if theme.dark { 0x34363A } else { 0xE4E6EB };
    let plain_fg = if theme.dark { 0xE2E5EC } else { 0x3B3F47 };
    let badge_rgb = status_badge.map(|k| icon_status_color(k, theme));
    crate::ui::glyphs::rex_pane_corner_icon(
        program,
        size_px,
        theme.dark,
        plain_bg,
        plain_fg,
        badge_rgb,
    )
}

/// Map an `IconStatusKind` to its theme RGB color for the Rex icon-corner badge dot.
pub fn icon_status_color(kind: crate::ui::glyphs::IconStatusKind, theme: &Theme) -> u32 {
    match kind {
        crate::ui::glyphs::IconStatusKind::Blocked => theme.blocked,
        crate::ui::glyphs::IconStatusKind::Error => theme.error,
        crate::ui::glyphs::IconStatusKind::Unseen => theme.accent,
        crate::ui::glyphs::IconStatusKind::Done => theme.online,
    }
}

/// Stacked Rex official brand program icon cards for multi-pane tabs or sessions.
pub fn stacked_program_badges(
    programs: &[String],
    size_px: f32,
    ring_bg: u32,
    theme: &Theme,
    fill_duplicates: bool,
    status_badge: Option<crate::ui::glyphs::IconStatusKind>,
) -> impl IntoElement {
    let plain_bg = if theme.dark { 0x34363A } else { 0xE4E6EB };
    let plain_fg = if theme.dark { 0xE2E5EC } else { 0x3B3F47 };
    let badge_rgb = status_badge.map(|k| icon_status_color(k, theme));
    crate::ui::glyphs::rex_stacked_icons(
        programs,
        size_px,
        ring_bg,
        plain_bg,
        plain_fg,
        fill_duplicates,
        badge_rgb,
    )
}

/// Vertically stacked Rex program icons (max 3, most-active in front) in a fixed-width sidebar
/// column so every session title aligns cleanly on the left edge.
pub fn vertical_session_badges(
    candidates: &[crate::ui::glyphs::SessionIconCandidate],
    theme: &Theme,
    status_badge: Option<crate::ui::glyphs::IconStatusKind>,
) -> impl IntoElement {
    let plain_bg = if theme.dark { 0x34363A } else { 0xE4E6EB };
    let plain_fg = if theme.dark { 0xE2E5EC } else { 0x3B3F47 };
    let badge_rgb = status_badge.map(|k| icon_status_color(k, theme));
    crate::ui::glyphs::rex_vertical_stacked_icons(
        candidates,
        28.0,
        theme.dark,
        plain_bg,
        plain_fg,
        badge_rgb,
    )
}
