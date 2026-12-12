#![allow(dead_code)]
use gpui::{div, px, rgb, rgba, Hsla, IntoElement, ParentElement, Styled};

/// Color tokens matched directly to Rex (macOS) dark & light surfaces plus curated themes.
#[derive(Clone, Copy, Debug)]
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

    pub const ALL: &'static [Theme] = &[
        Self::REX_DARK,
        Self::REX_LIGHT,
        Self::TOKYO_NIGHT,
        Self::CATPPUCCIN_MOCHA,
        Self::GRUVBOX_DARK,
        Self::SOLARIZED_LIGHT,
    ];

    pub fn by_name(name: &str) -> Self {
        Self::ALL
            .iter()
            .copied()
            .find(|t| t.id == name)
            .unwrap_or(Self::REX_DARK)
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

/// Brand mark & subtle badge color for programs (matching Rex macOS's rounded-square sidebar/tab badges).
pub fn program_badge(program: &str, theme: &Theme) -> impl IntoElement {
    let (glyph, bg, fg): (&str, u32, u32) = match program {
        "claude" | "claude-code" => ("✦", if theme.dark { 0x3D2620 } else { 0xFCEAE4 }, 0xD97757),
        "opencode" => ("OC", if theme.dark { 0x2B2E35 } else { 0xE6E8EE }, if theme.dark { 0xD0D4DC } else { 0x2C303A }),
        "codex" => ("CX", if theme.dark { 0x1E332B } else { 0xE4F5EC }, 0x3CA875),
        "gemini" => ("◆", if theme.dark { 0x202D42 } else { 0xE6EFFD }, 0x4A8BF5),
        "node" | "npm" | "bun" => ("N", if theme.dark { 0x233425 } else { 0xE5F4E7 }, 0x4CAE55),
        "python" | "python3" => ("py", if theme.dark { 0x223040 } else { 0xE4EFFA }, 0x488ED6),
        "cargo" | "rust" | "rustc" => ("Rs", if theme.dark { 0x3A2820 } else { 0xFBECE4 }, 0xD97542),
        "nvim" | "vim" => ("V", if theme.dark { 0x1F3527 } else { 0xE4F4EA }, 0x3FA962),
        "git" | "lazygit" => ("G", if theme.dark { 0x3A2622 } else { 0xFCEAE6 }, 0xD95C42),
        "docker" => ("D", if theme.dark { 0x1E2F42 } else { 0xE4EFFB }, 0x3B8CE0),
        _ => (
            ">_",
            if theme.dark { 0x34363A } else { 0xE4E6EB },
            if theme.dark { 0xB5B9C2 } else { 0x4A4E57 },
        ),
    };

    div()
        .w(px(18.0))
        .h(px(18.0))
        .rounded(px(5.0))
        .bg(rgb(bg))
        .text_color(rgb(fg))
        .text_size(px(9.5))
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .flex()
        .items_center()
        .justify_center()
        .flex_shrink_0()
        .child(glyph.to_string())
}
