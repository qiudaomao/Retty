#![allow(dead_code)]
use gpui::{rgb, rgba, Hsla, IntoElement};

/// Terminal colors & light/dark scheme synced to libghostty-vt, Rex (`set_theme`), and herdr-core (`display`/`FACTS`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TerminalThemeSpec {
    pub fg: u32,
    pub bg: u32,
    pub cursor: u32,
    pub dark: bool,
}

impl TerminalThemeSpec {
    pub fn fg_hex(&self) -> String {
        format!("#{:06x}", self.fg & 0x00FF_FFFF)
    }

    pub fn bg_hex(&self) -> String {
        format!("#{:06x}", self.bg & 0x00FF_FFFF)
    }

    pub fn cursor_hex(&self) -> String {
        format!("#{:06x}", self.cursor & 0x00FF_FFFF)
    }

    pub fn scheme(&self) -> &'static str {
        if self.dark { "dark" } else { "light" }
    }
}

/// Color tokens matched directly to Rex (macOS) dark & light surfaces plus curated themes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Theme {
    pub id: &'static str,
    pub name: &'static str,
    pub dark: bool,
    pub sidebar_bg: u32,
    pub sidebar_hover: u32,
    pub sidebar_active: u32,
    pub workspace_bg: u32,
    pub tabbar_bg: u32,
    pub tab_active_bg: u32,
    pub tab_hover_bg: u32,
    pub pane_bg: u32,
    /// In Rex macOS, pane titlebar shares the exact same background as the pane body.
    pub pane_header_bg: u32,
    pub pane_header_active_bg: u32,
    pub border: u32,
    pub border_subtle: u32,
    pub text: u32,
    pub text_dim: u32,
    pub text_faint: u32,
    pub accent: u32,
    pub accent_soft: u32,
    pub online: u32,
    pub working: u32,
    pub blocked: u32,
    pub error: u32,
    pub term_fg: u32,
    pub term_bg: u32,
    pub term_cursor: u32,
}

impl Theme {
    /// Exact dark charcoal / obsidian palette sampled from Rex.app (macOS).
    pub const REX_DARK: Self = Self {
        id: "rex-dark",
        name: "Rex Dark",
        dark: true,
        sidebar_bg: 0x242528,
        sidebar_hover: 0x2E3034,
        sidebar_active: 0x37393E,
        workspace_bg: 0x242528,
        tabbar_bg: 0x242528,
        tab_active_bg: 0x17181B,
        tab_hover_bg: 0x2E3034,
        pane_bg: 0x17181B,
        pane_header_bg: 0x17181B,
        pane_header_active_bg: 0x17181B,
        border: 0x34363C,
        border_subtle: 0x2C2E33,
        text: 0xE6E8EC,
        text_dim: 0x9599A1,
        text_faint: 0x6A6E76,
        accent: 0x5B9BF8,
        accent_soft: 0x5B9BF82E,
        online: 0x4CAF70,
        working: 0x5B9BF8,
        blocked: 0xD98842,
        error: 0xE05D5D,
        term_fg: 0xE6E8EC,
        term_bg: 0x17181B,
        term_cursor: 0x5B9BF8,
    };

    /// Exact clean macOS light palette sampled from Rex.app (macOS) light mode.
    pub const REX_LIGHT: Self = Self {
        id: "rex-light",
        name: "Rex Light",
        dark: false,
        sidebar_bg: 0xF3F3F6,
        sidebar_hover: 0xE9EAEF,
        sidebar_active: 0xE2E3E8,
        workspace_bg: 0xF3F3F6,
        tabbar_bg: 0xF3F3F6,
        tab_active_bg: 0xFFFFFF,
        tab_hover_bg: 0xE9EAEF,
        pane_bg: 0xFFFFFF,
        pane_header_bg: 0xFFFFFF,
        pane_header_active_bg: 0xFFFFFF,
        border: 0xDCDDE3,
        border_subtle: 0xE5E6EC,
        text: 0x1C1D20,
        text_dim: 0x62666F,
        text_faint: 0x91959E,
        accent: 0x2B72E8,
        accent_soft: 0x2B72E822,
        online: 0x2E9654,
        working: 0x2B72E8,
        blocked: 0xC97624,
        error: 0xCE3B3B,
        term_fg: 0x1E2025,
        term_bg: 0xFFFFFF,
        term_cursor: 0x2B72E8,
    };

    pub const TOKYO_NIGHT: Self = Self {
        id: "tokyo-night",
        name: "Tokyo Night",
        dark: true,
        sidebar_bg: 0x1F2335,
        sidebar_hover: 0x292E42,
        sidebar_active: 0x333A54,
        workspace_bg: 0x1F2335,
        tabbar_bg: 0x1F2335,
        tab_active_bg: 0x16161E,
        tab_hover_bg: 0x292E42,
        pane_bg: 0x16161E,
        pane_header_bg: 0x16161E,
        pane_header_active_bg: 0x16161E,
        border: 0x343B58,
        border_subtle: 0x292E42,
        text: 0xC0CAF5,
        text_dim: 0x8994C2,
        text_faint: 0x565F89,
        accent: 0x7AA2F7,
        accent_soft: 0x7AA2F730,
        online: 0x9ECE6A,
        working: 0x7AA2F7,
        blocked: 0xE0AF68,
        error: 0xF7768E,
        term_fg: 0xC0CAF5,
        term_bg: 0x16161E,
        term_cursor: 0x7AA2F7,
    };

    pub const CATPPUCCIN_MOCHA: Self = Self {
        id: "catppuccin-mocha",
        name: "Catppuccin",
        dark: true,
        sidebar_bg: 0x1E1E2E,
        sidebar_hover: 0x2A2B3D,
        sidebar_active: 0x313244,
        workspace_bg: 0x1E1E2E,
        tabbar_bg: 0x1E1E2E,
        tab_active_bg: 0x151520,
        tab_hover_bg: 0x2A2B3D,
        pane_bg: 0x151520,
        pane_header_bg: 0x151520,
        pane_header_active_bg: 0x151520,
        border: 0x3B3D52,
        border_subtle: 0x2C2D40,
        text: 0xCDD6F4,
        text_dim: 0xA6ADC8,
        text_faint: 0x6C7086,
        accent: 0x89B4FA,
        accent_soft: 0x89B4FA30,
        online: 0xA6E3A1,
        working: 0x89B4FA,
        blocked: 0xFAB387,
        error: 0xF38BA8,
        term_fg: 0xCDD6F4,
        term_bg: 0x151520,
        term_cursor: 0xF5E0DC,
    };

    pub const GRUVBOX_DARK: Self = Self {
        id: "gruvbox-dark",
        name: "Gruvbox Dark",
        dark: true,
        sidebar_bg: 0x282828,
        sidebar_hover: 0x32302F,
        sidebar_active: 0x3C3836,
        workspace_bg: 0x282828,
        tabbar_bg: 0x282828,
        tab_active_bg: 0x1D2021,
        tab_hover_bg: 0x32302F,
        pane_bg: 0x1D2021,
        pane_header_bg: 0x1D2021,
        pane_header_active_bg: 0x1D2021,
        border: 0x45403D,
        border_subtle: 0x363230,
        text: 0xEBDBB2,
        text_dim: 0xA89984,
        text_faint: 0x7C6F64,
        accent: 0xFE8019,
        accent_soft: 0xFE801930,
        online: 0xB8BB26,
        working: 0x83A598,
        blocked: 0xFABD2F,
        error: 0xFB4934,
        term_fg: 0xEBDBB2,
        term_bg: 0x1D2021,
        term_cursor: 0xFE8019,
    };

    pub const SOLARIZED_LIGHT: Self = Self {
        id: "solarized-light",
        name: "Solarized Light",
        dark: false,
        sidebar_bg: 0xEEE8D5,
        sidebar_hover: 0xE5DEC9,
        sidebar_active: 0xDCD5BE,
        workspace_bg: 0xEEE8D5,
        tabbar_bg: 0xEEE8D5,
        tab_active_bg: 0xFDF6E3,
        tab_hover_bg: 0xE5DEC9,
        pane_bg: 0xFDF6E3,
        pane_header_bg: 0xFDF6E3,
        pane_header_active_bg: 0xFDF6E3,
        border: 0xD3CCB5,
        border_subtle: 0xE0D9C4,
        text: 0x37474F,
        text_dim: 0x657B83,
        text_faint: 0x93A1A1,
        accent: 0x268BD2,
        accent_soft: 0x268BD226,
        online: 0x859900,
        working: 0x268BD2,
        blocked: 0xCB4B16,
        error: 0xDC322F,
        term_fg: 0x37474F,
        term_bg: 0xFDF6E3,
        term_cursor: 0x268BD2,
    };

    pub const CATPPUCCIN_LATTE: Self = Self {
        id: "catppuccin-latte",
        name: "Catppuccin Latte",
        dark: false,
        sidebar_bg: 0xE6E9EF,
        sidebar_hover: 0xDCE0E8,
        sidebar_active: 0xCCD0DA,
        workspace_bg: 0xE6E9EF,
        tabbar_bg: 0xE6E9EF,
        tab_active_bg: 0xEFF1F5,
        tab_hover_bg: 0xDCE0E8,
        pane_bg: 0xEFF1F5,
        pane_header_bg: 0xEFF1F5,
        pane_header_active_bg: 0xEFF1F5,
        border: 0xBCC0CC,
        border_subtle: 0xCCD0DA,
        text: 0x4C4F69,
        text_dim: 0x6C6F85,
        text_faint: 0x9CA0B0,
        accent: 0x1E66F5,
        accent_soft: 0x1E66F526,
        online: 0x40A02B,
        working: 0x1E66F5,
        blocked: 0xDF8E1D,
        error: 0xD20F39,
        term_fg: 0x4C4F69,
        term_bg: 0xEFF1F5,
        term_cursor: 0x1E66F5,
    };

    pub const GITHUB_LIGHT: Self = Self {
        id: "github-light",
        name: "GitHub Light",
        dark: false,
        sidebar_bg: 0xF6F8FA,
        sidebar_hover: 0xEAEEF2,
        sidebar_active: 0xDFE5EC,
        workspace_bg: 0xF6F8FA,
        tabbar_bg: 0xF6F8FA,
        tab_active_bg: 0xFFFFFF,
        tab_hover_bg: 0xEAEEF2,
        pane_bg: 0xFFFFFF,
        pane_header_bg: 0xFFFFFF,
        pane_header_active_bg: 0xFFFFFF,
        border: 0xD0D7DE,
        border_subtle: 0xE1E6EC,
        text: 0x1F2328,
        text_dim: 0x59636E,
        text_faint: 0x8C959F,
        accent: 0x0969DA,
        accent_soft: 0x0969DA22,
        online: 0x1A7F37,
        working: 0x0969DA,
        blocked: 0x9A6700,
        error: 0xCF222E,
        term_fg: 0x1F2328,
        term_bg: 0xFFFFFF,
        term_cursor: 0x0969DA,
    };

    pub const DARK_THEMES: &'static [Theme] = &[
        Self::REX_DARK,
        Self::TOKYO_NIGHT,
        Self::CATPPUCCIN_MOCHA,
        Self::GRUVBOX_DARK,
    ];

    pub const LIGHT_THEMES: &'static [Theme] = &[
        Self::REX_LIGHT,
        Self::SOLARIZED_LIGHT,
        Self::CATPPUCCIN_LATTE,
        Self::GITHUB_LIGHT,
    ];

    pub const ALL: &'static [Theme] = &[
        Self::REX_DARK,
        Self::TOKYO_NIGHT,
        Self::CATPPUCCIN_MOCHA,
        Self::GRUVBOX_DARK,
        Self::REX_LIGHT,
        Self::SOLARIZED_LIGHT,
        Self::CATPPUCCIN_LATTE,
        Self::GITHUB_LIGHT,
    ];

    pub fn by_name(name: &str) -> Self {
        Self::ALL
            .iter()
            .copied()
            .find(|t| t.id == name)
            .unwrap_or(Self::REX_DARK)
    }

    pub fn by_name_dark(name: &str) -> Self {
        Self::DARK_THEMES
            .iter()
            .copied()
            .find(|t| t.id == name)
            .unwrap_or(Self::REX_DARK)
    }

    pub fn by_name_light(name: &str) -> Self {
        Self::LIGHT_THEMES
            .iter()
            .copied()
            .find(|t| t.id == name)
            .unwrap_or(Self::REX_LIGHT)
    }

    /// Resolve the active Theme from `(appearance_mode, light_theme, dark_theme, system_dark)`.
    pub fn resolve(appearance: &str, light_theme: &str, dark_theme: &str, system_dark: bool) -> Self {
        let use_dark = match appearance {
            "dark" => true,
            "light" => false,
            _ => system_dark,
        };
        if use_dark {
            Self::by_name_dark(dark_theme)
        } else {
            Self::by_name_light(light_theme)
        }
    }

    pub fn terminal_spec(&self) -> TerminalThemeSpec {
        TerminalThemeSpec {
            fg: self.term_fg,
            bg: self.term_bg,
            cursor: self.term_cursor,
            dark: self.dark,
        }
    }

    #[inline]
    pub fn color(c: u32) -> Hsla {
        rgb(c).into()
    }

    #[inline]
    pub fn color_alpha(rgba_hex: u32) -> Hsla {
        rgba(rgba_hex).into()
    }
}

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
