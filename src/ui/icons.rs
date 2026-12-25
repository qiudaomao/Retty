use crate::ui::theme::Theme;
use gpui::{
    div, prelude::*, px, rgb, svg, AnyView, App, Context, FontWeight, IntoElement, Render,
    SharedString, Window,
};

// Crisp, uniform 16x16 Lucide-style stroke SVG icons (1.5px stroke, rounded caps & joins).
// Rendered natively by GPUI's `resvg` SVG pipeline and cached in the GPU texture atlas,
// ensuring identical optical weight, alignment, and Retina sharpness on macOS and Windows.

const SVG_SIDEBAR: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="black" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round"><rect x="2" y="2.5" width="12" height="11" rx="2"/><line x1="6" y1="2.5" x2="6" y2="13.5"/></svg>"#;

const SVG_EYE: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="black" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round"><path d="M1.5 8s2.4-4.2 6.5-4.2S14.5 8 14.5 8s-2.4 4.2-6.5 4.2S1.5 8 1.5 8z"/><circle cx="8" cy="8" r="1.9"/></svg>"#;

const SVG_GIT_BRANCH: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="black" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round"><line x1="4.5" y1="3" x2="4.5" y2="10.7"/><circle cx="11.5" cy="4.5" r="1.8"/><circle cx="4.5" cy="12.5" r="1.8"/><path d="M11.5 6.3a5.2 5.2 0 0 1-7 4.4"/></svg>"#;

const SVG_PIN: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="black" stroke-width="1.35" stroke-linecap="round" stroke-linejoin="round"><path d="M9.7 2.3l4 4-1.2 1.2-1-.4-2.5 2.5.4 2-1.1 1.1-2.5-2.5-3.3 3.3"/><path d="M5.8 10.2L3.3 7.7l1.1-1.1 2 .4 2.5-2.5-.4-1 1.2-1.2"/></svg>"#;

const SVG_COMMAND: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="black" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round"><path d="M6 6V4.25a1.75 1.75 0 1 0-1.75 1.75H6zm0 4v1.75a1.75 1.75 0 1 1-1.75-1.75H6zm4-4V4.25a1.75 1.75 0 1 1 1.75 1.75H10zm0 4v1.75a1.75 1.75 0 1 0 1.75-1.75H10zM6 6h4v4H6V6z"/></svg>"#;

const SVG_PLUS: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="black" stroke-width="1.6" stroke-linecap="round"><line x1="8" y1="3.2" x2="8" y2="12.8"/><line x1="3.2" y1="8" x2="12.8" y2="8"/></svg>"#;

const SVG_CLOSE: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="black" stroke-width="1.6" stroke-linecap="round"><line x1="4.2" y1="4.2" x2="11.8" y2="11.8"/><line x1="11.8" y1="4.2" x2="4.2" y2="11.8"/></svg>"#;

const SVG_SPLIT_RIGHT: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="black" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round"><rect x="2" y="2.5" width="12" height="11" rx="2"/><line x1="8" y1="2.5" x2="8" y2="13.5"/></svg>"#;

const SVG_SPLIT_DOWN: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="black" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round"><rect x="2" y="2.5" width="12" height="11" rx="2"/><line x1="2" y1="8" x2="14" y2="8"/></svg>"#;

const SVG_MAXIMIZE: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="black" stroke-width="1.45" stroke-linecap="round" stroke-linejoin="round"><polyline points="10 2.5 13.5 2.5 13.5 6"/><polyline points="6 13.5 2.5 13.5 2.5 10"/><line x1="13.5" y1="2.5" x2="9.3" y2="6.7"/><line x1="2.5" y1="13.5" x2="6.7" y2="9.3"/></svg>"#;

const SVG_MINIMIZE: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="black" stroke-width="1.45" stroke-linecap="round" stroke-linejoin="round"><polyline points="9.5 3 9.5 6.5 13 6.5"/><polyline points="6.5 13 6.5 9.5 3 9.5"/><line x1="13.5" y1="2.5" x2="9.5" y2="6.5"/><line x1="2.5" y1="13.5" x2="6.5" y2="9.5"/></svg>"#;

const SVG_FLOAT: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="black" stroke-width="1.35" stroke-linecap="round" stroke-linejoin="round"><path d="M9.5 3H3.5A1.5 1.5 0 0 0 2 4.5v7A1.5 1.5 0 0 0 3.5 13h7a1.5 1.5 0 0 0 1.5-1.5V10"/><rect x="6.5" y="2.2" width="7.3" height="5.6" rx="1.2"/></svg>"#;

const SVG_DOCK: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="black" stroke-width="1.35" stroke-linecap="round" stroke-linejoin="round"><rect x="2" y="2.5" width="12" height="11" rx="2"/><polyline points="10.2 6 7.5 8.7 7.5 6.2"/><line x1="10.5" y1="5.7" x2="7.5" y2="8.7"/><rect x="3.5" y="9.5" width="9" height="2.4" rx="0.6"/></svg>"#;

const SVG_NEW_FLOAT: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="black" stroke-width="1.35" stroke-linecap="round" stroke-linejoin="round"><path d="M8.5 3H3.5A1.5 1.5 0 0 0 2 4.5v7A1.5 1.5 0 0 0 3.5 13h7a1.5 1.5 0 0 0 1.5-1.5V9.5"/><rect x="6.8" y="2" width="7.2" height="5.8" rx="1.2"/><line x1="10.4" y1="3.6" x2="10.4" y2="6.2"/><line x1="9.1" y1="4.9" x2="11.7" y2="4.9"/></svg>"#;

const SVG_SETTINGS: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="black" stroke-width="1.35" stroke-linecap="round" stroke-linejoin="round"><circle cx="8" cy="8" r="2.2"/><path d="M13 8a5 5 0 0 0-.08-.88l1.33-1.03-1.2-2.08-1.57.53a5 5 0 0 0-1.52-.88L9.6 2h-3.2l-.36 1.66a5 5 0 0 0-1.52.88l-1.57-.53-1.2 2.08 1.33 1.03a5 5 0 0 0 0 1.76L1.75 9.91l1.2 2.08 1.57-.53a5 5 0 0 0 1.52.88L6.4 14h3.2l.36-1.66a5 5 0 0 0 1.52-.88l1.57.53 1.2-2.08-1.33-1.03c.05-.29.08-.58.08-.88z"/></svg>"#;

const SVG_SUN: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="black" stroke-width="1.35" stroke-linecap="round" stroke-linejoin="round"><circle cx="8" cy="8" r="2.8"/><line x1="8" y1="1.8" x2="8" y2="3.2"/><line x1="8" y1="12.8" x2="8" y2="14.2"/><line x1="1.8" y1="8" x2="3.2" y2="8"/><line x1="12.8" y1="8" x2="14.2" y2="8"/><line x1="3.6" y1="3.6" x2="4.6" y2="4.6"/><line x1="11.4" y1="11.4" x2="12.4" y2="12.4"/><line x1="12.4" y1="3.6" x2="11.4" y2="4.6"/><line x1="4.6" y1="11.4" x2="3.6" y2="12.4"/></svg>"#;

const SVG_REFRESH: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="black" stroke-width="1.45" stroke-linecap="round" stroke-linejoin="round"><path d="M13.2 8a5.2 5.2 0 1 1-1.35-3.5"/><polyline points="13.5 2.5 13.5 5.5 10.5 5.5"/></svg>"#;

const SVG_GLOBE: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="black" stroke-width="1.35" stroke-linecap="round" stroke-linejoin="round"><circle cx="8" cy="8" r="5.6"/><line x1="2.5" y1="8" x2="13.5" y2="8"/><path d="M8 2.4a8.2 8.2 0 0 1 2.2 5.6A8.2 8.2 0 0 1 8 13.6 8.2 8.2 0 0 1 5.8 8 8.2 8.2 0 0 1 8 2.4z"/></svg>"#;

const SVG_LAPTOP: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="black" stroke-width="1.35" stroke-linecap="round" stroke-linejoin="round"><rect x="3" y="3.5" width="10" height="7" rx="1.2"/><line x1="1.8" y1="12.5" x2="14.2" y2="12.5"/></svg>"#;

const SVG_ALERT: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="black" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round"><circle cx="8" cy="8" r="5.6"/><line x1="8" y1="5.2" x2="8" y2="8.4"/><circle cx="8" cy="10.7" r="0.5" fill="black"/></svg>"#;

const SVG_EDIT: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="black" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round"><path d="M11.3 2.7a1.5 1.5 0 0 1 2.1 2.1l-7.6 7.6-2.8.7.7-2.8 7.6-7.6z"/></svg>"#;

const SVG_SEARCH: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="black" stroke-width="1.45" stroke-linecap="round" stroke-linejoin="round"><circle cx="7.2" cy="7.2" r="4.3"/><line x1="10.5" y1="10.5" x2="13.5" y2="13.5"/></svg>"#;

const SVG_FILTER: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="black" stroke-width="1.35" stroke-linecap="round" stroke-linejoin="round"><circle cx="8" cy="8" r="5.8"/><line x1="4.8" y1="6" x2="11.2" y2="6"/><line x1="5.8" y1="8.2" x2="10.2" y2="8.2"/><line x1="6.9" y1="10.4" x2="9.1" y2="10.4"/></svg>"#;

const SVG_ARROW_UP: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="black" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"><polyline points="4.5 9.8 8 6.2 11.5 9.8"/></svg>"#;

const SVG_ARROW_DOWN: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="black" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"><polyline points="4.5 6.2 8 9.8 11.5 6.2"/></svg>"#;

const SVG_WIN_MINIMIZE: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="black" stroke-width="1.35" stroke-linecap="round"><line x1="3.5" y1="8.5" x2="12.5" y2="8.5"/></svg>"#;

const SVG_WIN_MAXIMIZE: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="black" stroke-width="1.3" stroke-linejoin="round"><rect x="3.5" y="3.5" width="9" height="9" rx="1"/></svg>"#;

const SVG_WIN_RESTORE: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="black" stroke-width="1.3" stroke-linecap="round" stroke-linejoin="round"><rect x="3" y="5" width="8" height="8" rx="1"/><path d="M5.5 5V3.8A.8.8 0 0 1 6.3 3h6a.8.8 0 0 1 .8.8v6a.8.8 0 0 1-.8.8H11"/></svg>"#;

const SVG_CHAT: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="black" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round"><path d="M13.5 7.6a5.1 5.1 0 0 1-.55 2.33A5.3 5.3 0 0 1 8.2 12.8a5.1 5.1 0 0 1-2.33-.55L2.5 13.5l1.25-3.37A5.1 5.1 0 0 1 3.2 7.8a5.3 5.3 0 0 1 2.87-4.75A5.1 5.1 0 0 1 8.4 2.5h.3a5.25 5.25 0 0 1 4.8 4.8v.3z"/><line x1="6" y1="6.8" x2="10.5" y2="6.8"/><line x1="6" y1="9.3" x2="9" y2="9.3"/></svg>"#;

const SVG_TERMINAL: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="black" stroke-width="1.45" stroke-linecap="round" stroke-linejoin="round"><rect x="2" y="2.8" width="12" height="10.4" rx="2"/><polyline points="4.8 6.4 7.1 8.2 4.8 10"/><line x1="8.3" y1="10" x2="11.2" y2="10"/></svg>"#;

const SVG_SEND_UP: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="black" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"><line x1="8" y1="12.5" x2="8" y2="3.8"/><polyline points="4.3 7.5 8 3.8 11.7 7.5"/></svg>"#;

const SVG_STOP: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="black" stroke="none"><rect x="4.5" y="4.5" width="7" height="7" rx="1.4"/></svg>"#;

const SVG_COPY: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="black" stroke-width="1.35" stroke-linecap="round" stroke-linejoin="round"><rect x="5.6" y="5.6" width="7.8" height="7.8" rx="1.5"/><path d="M3.8 10.4H3.4A1.4 1.4 0 0 1 2 9V3.4A1.4 1.4 0 0 1 3.4 2H9a1.4 1.4 0 0 1 1.4 1.4v.4"/></svg>"#;

const SVG_CHECK: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="black" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round"><polyline points="3.5 8.4 6.6 11.5 12.6 4.8"/></svg>"#;

const SVG_CHEVRON_LEFT: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="black" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"><polyline points="9.8 4.3 6.1 8 9.8 11.7"/></svg>"#;

const SVG_CHEVRON_RIGHT: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="black" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"><polyline points="6.2 4.3 9.9 8 6.2 11.7"/></svg>"#;

const SVG_PHONE_MODE: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="black" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round"><rect x="4.2" y="1.8" width="7.6" height="12.4" rx="1.6"/><line x1="6.8" y1="11.9" x2="9.2" y2="11.9"/></svg>"#;

const SVG_DESKTOP_MODE: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="black" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round"><rect x="2" y="2.5" width="12" height="11" rx="2"/><line x1="5.6" y1="2.5" x2="5.6" y2="13.5"/><line x1="5.6" y1="8" x2="14" y2="8"/></svg>"#;

const SVG_PAPERCLIP: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="black" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round"><path d="M12.6 7.4L7.1 12.9a3.1 3.1 0 0 1-4.4-4.4l5.8-5.8a2.1 2.1 0 0 1 3 3L5.7 11.5a1.1 1.1 0 0 1-1.5-1.5l5.1-5.1"/></svg>"#;

const SVG_IMAGE: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="black" stroke-width="1.35" stroke-linecap="round" stroke-linejoin="round"><rect x="2.2" y="2.8" width="11.6" height="10.4" rx="1.8"/><circle cx="5.7" cy="6.1" r="1.1"/><path d="M13.5 10.6L10.3 7.4 4.2 13.2"/></svg>"#;

const SVG_FILE_TEXT: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="black" stroke-width="1.35" stroke-linecap="round" stroke-linejoin="round"><path d="M9.5 2.2H4.2A1.4 1.4 0 0 0 2.8 3.6v8.8a1.4 1.4 0 0 0 1.4 1.4h7.6a1.4 1.4 0 0 0 1.4-1.4V5.9L9.5 2.2z"/><polyline points="9.5 2.2 9.5 5.9 13.2 5.9"/><line x1="5.4" y1="8.7" x2="10.6" y2="8.7"/><line x1="5.4" y1="11.1" x2="9" y2="11.1"/></svg>"#;

const SVG_WRENCH: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="black" stroke-width="1.35" stroke-linecap="round" stroke-linejoin="round"><path d="M10.4 2.5a3.3 3.3 0 0 0-3.9 4.2L2.6 10.6a1.3 1.3 0 0 0 1.8 1.8l3.9-3.9a3.3 3.3 0 0 0 4.2-3.9L10.7 6.4 9.1 4.8l1.8-1.8a3.5 3.5 0 0 0-.5-.5z"/></svg>"#;

fn svg_icon(data: &'static [u8], size_px: f32, color: u32) -> impl IntoElement {
    svg()
        .data(data)
        .w(px(size_px))
        .h(px(size_px))
        .flex_shrink_0()
        .text_color(rgb(color))
}

pub fn icon_sidebar(color: u32) -> impl IntoElement {
    svg_icon(SVG_SIDEBAR, 15.0, color)
}

pub fn icon_eye(color: u32) -> impl IntoElement {
    svg_icon(SVG_EYE, 15.0, color)
}

pub fn icon_git_branch(color: u32, size_px: f32) -> impl IntoElement {
    svg_icon(SVG_GIT_BRANCH, size_px, color)
}

pub fn icon_pin(color: u32, size_px: f32) -> impl IntoElement {
    svg_icon(SVG_PIN, size_px, color)
}

pub fn icon_command(color: u32) -> impl IntoElement {
    svg_icon(SVG_COMMAND, 14.5, color)
}

pub fn icon_plus(color: u32, size_px: f32) -> impl IntoElement {
    svg_icon(SVG_PLUS, size_px, color)
}

pub fn icon_close(color: u32, size_px: f32) -> impl IntoElement {
    svg_icon(SVG_CLOSE, size_px, color)
}

pub fn icon_split_right(color: u32) -> impl IntoElement {
    svg_icon(SVG_SPLIT_RIGHT, 14.0, color)
}

pub fn icon_split_down(color: u32) -> impl IntoElement {
    svg_icon(SVG_SPLIT_DOWN, 14.0, color)
}

pub fn icon_zoom(zoomed: bool, color: u32) -> impl IntoElement {
    svg_icon(if zoomed { SVG_MINIMIZE } else { SVG_MAXIMIZE }, 13.5, color)
}

pub fn icon_float(is_floating: bool, color: u32) -> impl IntoElement {
    svg_icon(if is_floating { SVG_DOCK } else { SVG_FLOAT }, 14.0, color)
}

pub fn icon_new_float(color: u32) -> impl IntoElement {
    svg_icon(SVG_NEW_FLOAT, 14.5, color)
}

pub fn icon_settings(color: u32) -> impl IntoElement {
    svg_icon(SVG_SETTINGS, 15.0, color)
}

pub fn icon_sun(color: u32) -> impl IntoElement {
    svg_icon(SVG_SUN, 15.0, color)
}

pub fn icon_refresh(color: u32, size_px: f32) -> impl IntoElement {
    svg_icon(SVG_REFRESH, size_px, color)
}

pub fn icon_globe(color: u32, size_px: f32) -> impl IntoElement {
    svg_icon(SVG_GLOBE, size_px, color)
}

pub fn icon_laptop(color: u32, size_px: f32) -> impl IntoElement {
    svg_icon(SVG_LAPTOP, size_px, color)
}

pub fn icon_alert(color: u32, size_px: f32) -> impl IntoElement {
    svg_icon(SVG_ALERT, size_px, color)
}

pub fn icon_edit(color: u32, size_px: f32) -> impl IntoElement {
    svg_icon(SVG_EDIT, size_px, color)
}

pub fn icon_search(color: u32, size_px: f32) -> impl IntoElement {
    svg_icon(SVG_SEARCH, size_px, color)
}

pub fn icon_filter(color: u32, size_px: f32) -> impl IntoElement {
    svg_icon(SVG_FILTER, size_px, color)
}

pub fn icon_arrow_up(color: u32, size_px: f32) -> impl IntoElement {
    svg_icon(SVG_ARROW_UP, size_px, color)
}

pub fn icon_arrow_down(color: u32, size_px: f32) -> impl IntoElement {
    svg_icon(SVG_ARROW_DOWN, size_px, color)
}

pub fn icon_chat(color: u32, size_px: f32) -> impl IntoElement {
    svg_icon(SVG_CHAT, size_px, color)
}

pub fn icon_terminal(color: u32, size_px: f32) -> impl IntoElement {
    svg_icon(SVG_TERMINAL, size_px, color)
}

pub fn icon_send_up(color: u32, size_px: f32) -> impl IntoElement {
    svg_icon(SVG_SEND_UP, size_px, color)
}

pub fn icon_stop(color: u32, size_px: f32) -> impl IntoElement {
    svg_icon(SVG_STOP, size_px, color)
}

pub fn icon_copy(color: u32, size_px: f32) -> impl IntoElement {
    svg_icon(SVG_COPY, size_px, color)
}

pub fn icon_check(color: u32, size_px: f32) -> impl IntoElement {
    svg_icon(SVG_CHECK, size_px, color)
}

pub fn icon_chevron_left(color: u32, size_px: f32) -> impl IntoElement {
    svg_icon(SVG_CHEVRON_LEFT, size_px, color)
}

pub fn icon_chevron_right(color: u32, size_px: f32) -> impl IntoElement {
    svg_icon(SVG_CHEVRON_RIGHT, size_px, color)
}

pub fn icon_phone_mode(color: u32) -> impl IntoElement {
    svg_icon(SVG_PHONE_MODE, 15.0, color)
}

pub fn icon_desktop_mode(color: u32) -> impl IntoElement {
    svg_icon(SVG_DESKTOP_MODE, 15.0, color)
}

pub fn icon_paperclip(color: u32, size_px: f32) -> impl IntoElement {
    svg_icon(SVG_PAPERCLIP, size_px, color)
}

pub fn icon_image(color: u32, size_px: f32) -> impl IntoElement {
    svg_icon(SVG_IMAGE, size_px, color)
}

pub fn icon_file_text(color: u32, size_px: f32) -> impl IntoElement {
    svg_icon(SVG_FILE_TEXT, size_px, color)
}

pub fn icon_wrench(color: u32, size_px: f32) -> impl IntoElement {
    svg_icon(SVG_WRENCH, size_px, color)
}

#[allow(dead_code)]
pub fn icon_win_close(color: u32, group_name: &'static str) -> impl IntoElement {
    svg()
        .data(SVG_CLOSE)
        .w(px(12.0))
        .h(px(12.0))
        .flex_shrink_0()
        .text_color(rgb(color))
        .group_hover(group_name, |s| s.text_color(rgb(0xFFFFFF)))
}

#[allow(dead_code)]
pub fn icon_win_minimize(color: u32) -> impl IntoElement {
    svg_icon(SVG_WIN_MINIMIZE, 12.0, color)
}

#[allow(dead_code)]
pub fn icon_win_maximize(maximized: bool, color: u32) -> impl IntoElement {
    svg_icon(
        if maximized {
            SVG_WIN_RESTORE
        } else {
            SVG_WIN_MAXIMIZE
        },
        12.0,
        color,
    )
}

/// Sleek native-styled hover tooltip showing a label and optional shortcut badge.
pub struct TooltipView {
    label: SharedString,
    shortcut: Option<SharedString>,
    theme: Theme,
}

impl Render for TooltipView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.theme;
        div()
            .px(px(8.0))
            .py(px(4.5))
            .rounded(px(7.0))
            .bg(rgb(t.sidebar_bg))
            .border_1()
            .border_color(rgb(t.border))
            .shadow_md()
            .flex()
            .items_center()
            .gap(px(6.0))
            .child(
                div()
                    .text_size(px(11.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(t.text))
                    .child(self.label.clone()),
            )
            .when_some(self.shortcut.clone(), |el, sc| {
                el.child(
                    div()
                        .px(px(4.5))
                        .py(px(1.0))
                        .rounded(px(4.0))
                        .bg(rgb(t.pane_bg))
                        .border_1()
                        .border_color(rgb(t.border_subtle))
                        .text_size(px(10.0))
                        .text_color(rgb(t.text_dim))
                        .child(sc),
                )
            })
    }
}

/// Build a GPUI `.tooltip(...)` callback displaying a localized hover hint + optional shortcut.
pub fn hover_tooltip(
    label: impl Into<SharedString>,
    shortcut: Option<String>,
    theme: Theme,
) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    let label: SharedString = label.into();
    let shortcut: Option<SharedString> = shortcut.filter(|s| !s.is_empty()).map(SharedString::from);
    move |_window, cx| {
        let label = label.clone();
        let shortcut = shortcut.clone();
        cx.new(move |_| TooltipView {
            label,
            shortcut,
            theme,
        })
        .into()
    }
}
