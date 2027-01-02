use crate::config::WindowsShortcutPreset;
use crate::image_preview::{
    decode_file_url_to_path, extract_http_url, is_http_url, is_image_extension,
    ImagePreviewSource,
};
use crate::rex::data::{LiveTerminalState, StreamStatus};
use crate::state::host::{Backend, FileAttachment, HostCommand};
use crate::ui::i18n::Lang;
use crate::ui::theme::Theme;
use crate::vt::ffi::RETTY_FLAG_WIDE;
use crate::vt::{
    RETTY_FLAG_BG_CUSTOM, RETTY_FLAG_BOLD, RETTY_FLAG_DIM, RETTY_FLAG_FG_CUSTOM,
    RETTY_FLAG_INVERSE, RETTY_FLAG_INVISIBLE, RETTY_FLAG_ITALIC, RETTY_FLAG_SPACER_TAIL,
    RETTY_FLAG_STRIKETHROUGH, RETTY_FLAG_UNDERLINE, RettyImagePlacement,
};
use gpui::{
    bounds, canvas, div, fill, outline, point, prelude::*, px, rgb, rgba, size, BorderStyle,
    Bounds, ClipboardEntry, ContentMask, Context, Corners, ElementInputHandler, EntityInputHandler,
    ExternalPaths, FocusHandle, Focusable, Font, FontFallbacks, FontStyle, FontWeight, Hsla,
    ImageFormat, IntoElement, KeyDownEvent, Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, Pixels, Point, Render, RenderImage, ScrollDelta, ScrollEvent, ShapedLine,
    SharedString, StrikethroughStyle, Task, TextAlign, TextRun, UTF16Selection, UnderlineStyle,
    Window,
};
use smallvec::SmallVec;
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

fn installed_font_set(window: &Window) -> &'static HashSet<String> {
    static FONTS: OnceLock<HashSet<String>> = OnceLock::new();
    FONTS.get_or_init(|| {
        window
            .text_system()
            .all_font_names()
            .into_iter()
            .map(|n| n.to_ascii_lowercase())
            .collect()
    })
}

/// Resolve `preferred` to a guaranteed-installed monospace font on the current OS so a missing
/// configured font (e.g. `"JetBrains Mono"` or `"monospace"` on Linux) never falls back to a
/// proportional system/CJK sans font!
fn resolve_effective_mono_font(preferred: &str, window: &Window) -> SharedString {
    let installed = installed_font_set(window);
    let trimmed = preferred.trim();
    if !trimmed.is_empty()
        && !trimmed.eq_ignore_ascii_case("monospace")
        && installed.contains(&trimmed.to_ascii_lowercase())
    {
        return SharedString::from(trimmed.to_string());
    }
    let candidates: &[&str] = if cfg!(target_os = "macos") {
        &["Menlo", "SF Mono", "JetBrains Mono", "Fira Code", "Hack", "Monaco", "Courier New"]
    } else if cfg!(target_os = "windows") {
        &["Cascadia Mono", "Consolas", "JetBrains Mono", "Fira Code", "Hack", "Courier New"]
    } else {
        &[
            "Noto Sans Mono",
            "Fira Code",
            "Hack",
            "JetBrains Mono",
            "DejaVu Sans Mono",
            "Liberation Mono",
            "Adwaita Mono",
            "Ubuntu Mono",
            "Source Code Pro",
            "IBM Plex Mono",
        ]
    };
    for &cand in candidates {
        if installed.contains(&cand.to_ascii_lowercase()) {
            return SharedString::from(cand);
        }
    }
    SharedString::from(crate::config::default_font_family())
}

#[derive(Clone, Debug)]
pub enum TerminalViewEvent {
    OpenImagePreview {
        host_id: String,
        block_id: String,
        source: ImagePreviewSource,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HoveredLinkKind {
    Url,
    ImageUrl,
    ImagePath,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct HoveredLink {
    row: u16,
    col_start: u16,
    col_end: u16,
    url: String,
    kind: HoveredLinkKind,
}

struct CachedShapedRun {
    col: u16,
    row_offset: u16,
    line: ShapedLine,
}

#[derive(PartialEq)]
struct ShapedTextCacheKey {
    frame_gen: u64,
    font_family: SharedString,
    font_size_bits: u32,
    cell_w_bits: u32,
    visible_cols: u16,
    row_start: u16,
    row_end: u16,
    default_fg: u32,
    default_bg: u32,
}

struct ShapedTextCache {
    key: ShapedTextCacheKey,
    runs: Arc<Vec<CachedShapedRun>>,
}

#[derive(Clone, Copy, Default)]
struct CanvasMetrics {
    origin_x: f32,
    origin_y: f32,
    canvas_height: f32,
    cell_w: f32,
    cell_h: f32,
    scale_factor: f32,
    pad_x: f32,
    pad_y: f32,
    fit_cols: u16,
    fit_rows: u16,
    row_start: u16,
}

impl CanvasMetrics {
    /// Convert window-space pointer position to surface-space `(x, y)` pixels and 0-based `(col, row)`.
    fn hit_test(&self, pos: Point<Pixels>) -> (f32, f32, u16, u16) {
        let local_x = (f32::from(pos.x) - self.origin_x - self.pad_x).max(0.0);
        let local_y = (f32::from(pos.y) - self.origin_y - self.pad_y).max(0.0);
        let cw = self.cell_w.max(1.0);
        let ch = self.cell_h.max(1.0);
        let col = ((local_x / cw).floor() as u16).min(self.fit_cols.saturating_sub(1));
        let row = ((local_y / ch).floor() as u16).min(self.fit_rows.saturating_sub(1));
        (local_x, local_y, col, row)
    }

    /// Return signed viewport scroll delta (negative = up into history, positive = down) when
    /// dragging above the top edge or below the bottom edge of the terminal grid.
    fn edge_autoscroll_delta(&self, pos: Point<Pixels>) -> i32 {
        let ch = self.cell_h.max(12.0);
        let top = self.origin_y + self.pad_y;
        let bot = top + self.fit_rows as f32 * ch;
        let y = f32::from(pos.y);
        if y < top {
            -(((top - y) / ch).ceil() as i32).clamp(1, 5)
        } else if y > bot {
            (((y - bot) / ch).ceil() as i32).clamp(1, 5)
        } else {
            0
        }
    }
}

/// Interactive GPU-rendered terminal view backed by `libghostty-vt` and a Rex data stream.
/// Supports Kitty keyboard encoding, mouse tracking + drag text selection, smooth scrollback & TUI
/// wheel forwarding, and Kitty Graphics Protocol GPU image rendering.
pub struct TerminalView {
    pub host_id: String,
    pub session_id: String,
    pub block_id: String,
    pub backend: Arc<Backend>,
    pub state: Arc<LiveTerminalState>,
    pub focus_handle: FocusHandle,
    pub font_size: f32,
    pub font_family: SharedString,
    pub theme: Theme,
    pub lang: Lang,
    pub copy_on_select: bool,
    pub windows_shortcut_preset: WindowsShortcutPreset,
    pub focused_pane: bool,
    /// Human-readable label of the peer client currently owning this terminal's size (if another client).
    pub peer_owner: Option<String>,

    last_sent_size: Option<(u16, u16, u32, u32)>,
    last_takeover_at: Option<std::time::Instant>,
    pending_resize: Option<(u16, u16, u32, u32)>,
    resize_task: Option<Task<()>>,
    was_live: bool,
    was_window_active: bool,
    last_stream_gen: u64,
    metrics: CanvasMetrics,
    scroll_accum: f32,
    pressed_button: Option<MouseButton>,
    selecting: bool,
    drag_pointer_pos: Option<Point<Pixels>>,
    autoscroll_delta: i32,
    autoscroll_task: Option<Task<()>>,
    /// Active Cmd/Ctrl-hovered OSC 8 or plain-text URL span.
    hovered_link: Option<HoveredLink>,
    /// Whether the user is currently dragging the right-edge scrollback thumb.
    scrollbar_dragging: bool,
    /// In-progress IME composition (e.g. Chinese Pinyin preedit), drawn underlined at the cursor.
    marked_text: Option<String>,

    // Cached GPU textures for Kitty Graphics Protocol keyed by (image_id, generation)
    kitty_cache: HashMap<(u32, u64), Arc<RenderImage>>,
    // Cached monospace cell width per (effective_family, font_size_bits)
    cell_w_cache: Option<(SharedString, u32, f32)>,
    // Cached shaped terminal lines keyed by frame_gen + font/viewport metrics so animation ticks
    // never re-run HarfBuzz/CoreText shaping on unchanged terminal frames.
    shaped_text_cache: Option<ShapedTextCache>,
}

impl TerminalView {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        host_id: String,
        session_id: String,
        block_id: String,
        backend: Arc<Backend>,
        font_size: f32,
        font_family: String,
        theme: Theme,
        lang: Lang,
        copy_on_select: bool,
        windows_shortcut_preset: WindowsShortcutPreset,
        focused_pane: bool,
        cx: &mut Context<Self>,
    ) -> Self {
        let state = backend.ensure_terminal(&host_id, &session_id, &block_id);
        let focus_handle = cx.focus_handle();
        Self {
            host_id,
            session_id,
            block_id,
            backend,
            state,
            focus_handle,
            font_size,
            font_family: font_family.into(),
            theme,
            lang,
            copy_on_select,
            windows_shortcut_preset,
            focused_pane,
            peer_owner: None,
            last_sent_size: None,
            last_takeover_at: None,
            pending_resize: None,
            resize_task: None,
            was_live: false,
            was_window_active: false,
            last_stream_gen: 0,
            metrics: CanvasMetrics::default(),
            scroll_accum: 0.0,
            pressed_button: None,
            selecting: false,
            drag_pointer_pos: None,
            autoscroll_delta: 0,
            autoscroll_task: None,
            hovered_link: None,
            scrollbar_dragging: false,
            marked_text: None,
            kitty_cache: HashMap::new(),
            cell_w_cache: None,
            shaped_text_cache: None,
        }
    }

    pub fn selected_text_single_line(&self) -> Option<String> {
        let text = self.state.selection_text()?;
        let trimmed = text.trim();
        if trimmed.is_empty() || trimmed.contains('\n') {
            None
        } else {
            Some(trimmed.to_string())
        }
    }

    pub fn copy_to_clipboard(&self, cx: &mut Context<Self>) {
        let text = if let Some(sel_text) = self.state.selection_text() {
            sel_text
        } else {
            self.state.snapshot_frame().plain_text()
        };
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
    }

    pub fn paste_from_clipboard(&mut self, cx: &mut Context<Self>) {
        let Some(item) = cx.read_from_clipboard() else {
            return;
        };

        // 1. Prioritize copied files (e.g. Finder Cmd+C / Explorer Ctrl+C), since macOS pasteboard
        //    also includes a plain-text filename alongside NSFilenamesPboardType.
        let mut paths: Vec<PathBuf> = Vec::new();
        for entry in &item.entries {
            if let ClipboardEntry::ExternalPaths(ep) = entry {
                paths.extend(ep.0.iter().cloned());
            }
        }
        if !paths.is_empty() {
            self.attach_external_paths(paths, cx);
            return;
        }

        // 2. Next, check for in-memory clipboard images (screenshots, browser Copy Image, Preview).
        //    Use `read_clipboard_image` so macOS pasteboards carrying both PNG/TIFF and plain-text
        //    metadata (e.g. browser Copy Image, WeChat, Snipaste, CleanShot) are never dropped.
        if let Some((name, bytes)) = read_clipboard_image(&item) {
            self.ensure_size_ownership_on_input(cx);
            self.state.scroll_bottom();
            self.state.selection_clear();
            self.backend.send(HostCommand::AttachFiles {
                host_id: self.host_id.clone(),
                session_id: self.session_id.clone(),
                block_id: self.block_id.clone(),
                items: vec![FileAttachment::Bytes { name, bytes }],
            });
            cx.notify();
            return;
        }

        // 3. Fall back to plain text paste.
        if let Some(text) = item.text() {
            if !text.is_empty() {
                self.ensure_size_ownership_on_input(cx);
                self.state.scroll_bottom();
                self.state.selection_clear();
                self.backend.send(HostCommand::PasteBlock {
                    host_id: self.host_id.clone(),
                    session_id: self.session_id.clone(),
                    block_id: self.block_id.clone(),
                    text,
                });
            }
        }
    }

    pub fn attach_external_paths(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        let items: Vec<FileAttachment> = paths
            .into_iter()
            .filter(|p| !p.as_os_str().is_empty())
            .map(FileAttachment::LocalPath)
            .collect();
        if items.is_empty() {
            return;
        }
        self.ensure_size_ownership_on_input(cx);
        self.state.scroll_bottom();
        self.state.selection_clear();
        self.hovered_link = None;
        self.backend.send(HostCommand::AttachFiles {
            host_id: self.host_id.clone(),
            session_id: self.session_id.clone(),
            block_id: self.block_id.clone(),
            items,
        });
        cx.notify();
    }

    pub fn invalidate_size(&mut self) {
        self.last_sent_size = None;
        self.pending_resize = None;
        self.resize_task = None;
    }

    pub fn sync_appearance(
        &mut self,
        font_size: f32,
        font_family: &str,
        theme: Theme,
        lang: Lang,
        copy_on_select: bool,
        focused_pane: bool,
    ) -> bool {
        let font_changed =
            (self.font_size - font_size).abs() > 0.01 || self.font_family.as_ref() != font_family;
        let changed = font_changed
            || self.theme != theme
            || self.lang != lang
            || self.copy_on_select != copy_on_select
            || self.focused_pane != focused_pane;
        if !changed {
            return false;
        }
        if font_changed || (focused_pane && !self.focused_pane && self.peer_owner.is_none()) {
            self.invalidate_size();
        }
        self.font_size = font_size;
        if self.font_family.as_ref() != font_family {
            self.font_family = SharedString::from(font_family.to_string());
        }
        self.theme = theme;
        self.lang = lang;
        self.copy_on_select = copy_on_select;
        self.focused_pane = focused_pane;
        true
    }

    pub fn take_over_size(&mut self, cx: &mut Context<Self>) {
        let cols = self.metrics.fit_cols;
        let rows = self.metrics.fit_rows;
        if cols < 4 || rows < 2 {
            return;
        }
        let scale = self.metrics.scale_factor.max(1.0);
        let cell_w = (self.metrics.cell_w * scale).round().max(1.0) as u32;
        let cell_h = (self.metrics.cell_h * scale).round().max(1.0) as u32;
        self.last_sent_size = Some((cols, rows, cell_w, cell_h));
        self.last_takeover_at = Some(std::time::Instant::now());
        self.pending_resize = None;
        self.resize_task = None;
        self.backend.send(HostCommand::TakeOverBlock {
            host_id: self.host_id.clone(),
            session_id: self.session_id.clone(),
            block_id: self.block_id.clone(),
            cols,
            rows,
            cell_w,
            cell_h,
        });
        cx.notify();
    }

    /// Take over PTY size ownership when the user types or pastes into a pane currently
    /// owned/sized by another client (e.g. mobile), throttled briefly so rapid keystrokes
    /// don't spam redundant resize requests while the first takeover is in flight.
    fn ensure_size_ownership_on_input(&mut self, cx: &mut Context<Self>) {
        let recently_taken_over = self
            .last_takeover_at
            .is_some_and(|t| t.elapsed() < Duration::from_millis(250));

        if self.metrics.fit_cols >= 4 && self.metrics.fit_rows >= 2 {
            let frame = self.state.snapshot_frame();
            let scale = self.metrics.scale_factor.max(1.0);
            let phys_cw = (self.metrics.cell_w * scale).round().max(1.0) as u32;
            let phys_ch = (self.metrics.cell_h * scale).round().max(1.0) as u32;
            let target = (self.metrics.fit_cols, self.metrics.fit_rows, phys_cw, phys_ch);
            let size_diff = (frame.cols, frame.rows) != (self.metrics.fit_cols, self.metrics.fit_rows);
            let cell_px_diff = self.peer_owner.is_some()
                && frame.cell_width_px > 0
                && frame.cell_height_px > 0
                && (frame.cell_width_px != phys_cw || frame.cell_height_px != phys_ch);

            if size_diff || cell_px_diff {
                if !(recently_taken_over && self.last_sent_size == Some(target)) {
                    self.take_over_size(cx);
                }
                return;
            }
        }

        if self.peer_owner.is_some() && !recently_taken_over {
            self.last_takeover_at = Some(std::time::Instant::now());
            self.backend.send(HostCommand::OwnBlock {
                host_id: self.host_id.clone(),
                session_id: self.session_id.clone(),
                block_id: self.block_id.clone(),
            });
        }
    }

    fn send_bytes(&self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        self.backend.mark_seen(&self.host_id, &self.block_id);
        let text = String::from_utf8_lossy(bytes).into_owned();
        self.backend.send(HostCommand::WriteBlock {
            host_id: self.host_id.clone(),
            session_id: self.session_id.clone(),
            block_id: self.block_id.clone(),
            text,
        });
    }

    fn mods_bits(m: &Modifiers) -> u16 {
        let mut bits = 0u16;
        if m.shift {
            bits |= 1 << 0;
        }
        if m.control {
            bits |= 1 << 1;
        }
        if m.alt {
            bits |= 1 << 2;
        }
        if m.platform {
            bits |= 1 << 3;
        }
        bits
    }

    fn ghostty_button(btn: MouseButton) -> u8 {
        match btn {
            MouseButton::Left => 1,
            MouseButton::Right => 2,
            MouseButton::Middle => 3,
            _ => 0,
        }
    }

    fn send_mouse_to_terminal(&self, action: u8, button: u8, mods: &Modifiers, any_pressed: bool, pos: Point<Pixels>) {
        if self.metrics.cell_w < 1.0 || self.metrics.cell_h < 1.0 {
            return;
        }
        let (x_px, y_px, _, _) = self.metrics.hit_test(pos);
        let frame = self.state.snapshot_frame();
        let scale = self.metrics.scale_factor.max(1.0);
        let cw = if frame.cell_width_px > 0 {
            frame.cell_width_px
        } else {
            (self.metrics.cell_w * scale).round().max(1.0) as u32
        };
        let ch = if frame.cell_height_px > 0 {
            frame.cell_height_px
        } else {
            (self.metrics.cell_h * scale).round().max(1.0) as u32
        };
        let sx = cw as f32 / self.metrics.cell_w.max(1.0);
        let sy = ch as f32 / self.metrics.cell_h.max(1.0);
        let sw = frame.cols.max(1) as u32 * cw;
        let sh = frame.rows.max(1) as u32 * ch;
        if let Some(bytes) = self.state.encode_mouse(
            action,
            button,
            Self::mods_bits(mods),
            any_pressed,
            x_px * sx,
            y_px * sy,
            sw,
            sh,
            cw,
            ch,
        ) {
            self.send_bytes(&bytes);
        }
    }

    fn link_modifier_held(mods: &Modifiers) -> bool {
        if cfg!(target_os = "macos") {
            mods.platform && !mods.control && !mods.alt
        } else {
            mods.control && !mods.alt && !mods.platform
        }
    }

    fn resolve_link_at(&self, col: u16, abs_row: u16) -> Option<HoveredLink> {
        if let Some((sc, ec, uri)) = self.state.hyperlink_at(col, abs_row) {
            let (kind, target) = classify_uri(&uri);
            return Some(HoveredLink {
                row: abs_row,
                col_start: sc,
                col_end: ec,
                url: target,
                kind,
            });
        }
        let frame = self.state.snapshot_frame();
        if abs_row >= frame.rows || col >= frame.cols {
            return None;
        }
        let (sc, ec, target, kind) = detect_link_in_frame_row(&frame, abs_row, col)?;
        Some(HoveredLink {
            row: abs_row,
            col_start: sc,
            col_end: ec,
            url: target,
            kind,
        })
    }

    fn scrub_scrollbar_to(&self, y_px: f32) {
        let frame = self.state.snapshot_frame();
        if frame.scrollback_rows == 0 {
            return;
        }
        let m_h = self.metrics.canvas_height.max(40.0);
        let track_top = self.metrics.origin_y + 8.0;
        let track_h = (m_h - 16.0).max(24.0);
        let total = frame.scrollback_rows as f32 + frame.rows.max(1) as f32;
        let thumb_h = (track_h * (frame.rows.max(1) as f32 / total)).clamp(20.0, track_h);
        let scrollable = (track_h - thumb_h).max(1.0);
        let frac = ((y_px - track_top - thumb_h * 0.5) / scrollable).clamp(0.0, 1.0);
        let target = (frac * frame.scrollback_rows as f32).round() as u32;
        self.state.scroll_to_offset(target);
    }

    fn handle_mouse_down(&mut self, button: MouseButton, ev: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if button == MouseButton::Left && Self::link_modifier_held(&ev.modifiers) {
            let (_, _, col, row) = self.metrics.hit_test(ev.position);
            let abs_row = row.saturating_add(self.metrics.row_start);
            if let Some(link) = self.resolve_link_at(col, abs_row) {
                match link.kind {
                    HoveredLinkKind::Url => {
                        cx.open_url(&link.url);
                    }
                    HoveredLinkKind::ImageUrl => {
                        cx.emit(TerminalViewEvent::OpenImagePreview {
                            host_id: self.host_id.clone(),
                            block_id: self.block_id.clone(),
                            source: ImagePreviewSource::Url(link.url),
                        });
                    }
                    HoveredLinkKind::ImagePath => {
                        cx.emit(TerminalViewEvent::OpenImagePreview {
                            host_id: self.host_id.clone(),
                            block_id: self.block_id.clone(),
                            source: ImagePreviewSource::from_raw(link.url, self.state.pwd()),
                        });
                    }
                }
                cx.stop_propagation();
                return;
            }
        }
        window.focus(&self.focus_handle, cx);
        self.backend.mark_seen(&self.host_id, &self.block_id);
        // Clicking the terminal takes over ownership & immediately fits to Retty's local pane size.
        if self.metrics.fit_cols >= 4 && self.metrics.fit_rows >= 2 {
            let frame = self.state.snapshot_frame();
            let scale = self.metrics.scale_factor.max(1.0);
            let phys_cw = (self.metrics.cell_w * scale).round().max(1.0) as u32;
            let phys_ch = (self.metrics.cell_h * scale).round().max(1.0) as u32;
            let cell_px_diff = self.peer_owner.is_some()
                && frame.cell_width_px > 0
                && frame.cell_height_px > 0
                && (frame.cell_width_px != phys_cw || frame.cell_height_px != phys_ch);
            if (frame.cols, frame.rows) != (self.metrics.fit_cols, self.metrics.fit_rows) || cell_px_diff {
                self.take_over_size(cx);
            } else if self.peer_owner.is_some() {
                self.backend.send(HostCommand::OwnBlock {
                    host_id: self.host_id.clone(),
                    session_id: self.session_id.clone(),
                    block_id: self.block_id.clone(),
                });
            }
        } else if self.peer_owner.is_some() {
            self.backend.send(HostCommand::OwnBlock {
                host_id: self.host_id.clone(),
                session_id: self.session_id.clone(),
                block_id: self.block_id.clone(),
            });
        }
        self.pressed_button = Some(button);

        if self.state.mouse_tracking() && !ev.modifiers.shift {
            self.stop_selection_autoscroll();
            self.state.selection_clear();
            self.selecting = false;
            self.drag_pointer_pos = None;
            self.send_mouse_to_terminal(0, Self::ghostty_button(button), &ev.modifiers, true, ev.position);
        } else if button == MouseButton::Left {
            self.stop_selection_autoscroll();
            let (_, _, col, row) = self.metrics.hit_test(ev.position);
            let abs_row = row.saturating_add(self.metrics.row_start);
            let click_phase = if ev.click_count <= 1 {
                1
            } else {
                ((ev.click_count - 1) % 3) + 1
            };
            let granularity: u8 = match click_phase {
                2 => 1, // Word
                3 => 2, // Line
                _ => 0, // Char
            };
            self.state.selection_begin(col, abs_row, granularity);
            self.selecting = true;
            self.drag_pointer_pos = Some(ev.position);
            cx.notify();
        }
    }

    fn stop_selection_autoscroll(&mut self) {
        self.autoscroll_delta = 0;
        self.autoscroll_task = None;
    }

    fn ensure_selection_autoscroll(&mut self, cx: &mut Context<Self>) {
        if self.autoscroll_delta == 0 {
            self.autoscroll_task = None;
            return;
        }
        if self.autoscroll_task.is_some() {
            return;
        }
        self.autoscroll_task = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(50))
                    .await;
                let keep_going = this
                    .update(cx, |view, cx| {
                        if !view.selecting || view.autoscroll_delta == 0 {
                            view.autoscroll_task = None;
                            return false;
                        }
                        let delta = view.autoscroll_delta;
                        view.state.scroll_delta(delta);
                        if let Some(pos) = view.drag_pointer_pos {
                            let (_, _, col, row) = view.metrics.hit_test(pos);
                            let abs_row = row.saturating_add(view.metrics.row_start);
                            view.state.selection_update(col, abs_row);
                        }
                        cx.notify();
                        true
                    })
                    .unwrap_or(false);
                if !keep_going {
                    break;
                }
            }
        }));
    }

    fn finish_selection(&mut self, cx: &mut Context<Self>) {
        self.selecting = false;
        self.drag_pointer_pos = None;
        self.stop_selection_autoscroll();
        if let Some(text) = self.state.selection_text() {
            if self.copy_on_select && !text.is_empty() {
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
            }
        } else {
            self.state.selection_clear();
        }
    }

    fn handle_mouse_up(&mut self, button: MouseButton, ev: &MouseUpEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let _was_pressed = self.pressed_button.take();
        if self.scrollbar_dragging && button == MouseButton::Left {
            self.scrollbar_dragging = false;
            cx.notify();
            return;
        }
        // Once a native selection gesture has started (including Shift+drag in mouse-tracking TUIs),
        // always finalize & copy it on left-button release even if Shift was released first.
        if self.selecting && button == MouseButton::Left {
            self.finish_selection(cx);
            cx.notify();
        } else if self.state.mouse_tracking() && !ev.modifiers.shift {
            self.send_mouse_to_terminal(1, Self::ghostty_button(button), &ev.modifiers, false, ev.position);
        }
    }

    fn handle_mouse_move(&mut self, ev: &MouseMoveEvent, _window: &mut Window, cx: &mut Context<Self>) {
        if self.scrollbar_dragging {
            if ev.pressed_button == Some(MouseButton::Left) {
                self.scrub_scrollbar_to(f32::from(ev.position.y));
                cx.notify();
            } else {
                self.scrollbar_dragging = false;
                cx.notify();
            }
            return;
        }
        let any_pressed = ev.pressed_button.is_some() || self.pressed_button.is_some();
        if !any_pressed && !self.selecting {
            let next_link = if Self::link_modifier_held(&ev.modifiers) {
                let (_, _, col, row) = self.metrics.hit_test(ev.position);
                let abs_row = row.saturating_add(self.metrics.row_start);
                self.resolve_link_at(col, abs_row)
            } else {
                None
            };
            if next_link != self.hovered_link {
                self.hovered_link = next_link;
                cx.notify();
            }
        } else if self.hovered_link.is_some() {
            self.hovered_link = None;
            cx.notify();
        }
        if self.selecting {
            if ev.pressed_button == Some(MouseButton::Left) {
                self.drag_pointer_pos = Some(ev.position);
                let (_, _, col, row) = self.metrics.hit_test(ev.position);
                let abs_row = row.saturating_add(self.metrics.row_start);
                self.state.selection_update(col, abs_row);
                self.autoscroll_delta = self.metrics.edge_autoscroll_delta(ev.position);
                self.ensure_selection_autoscroll(cx);
                cx.notify();
            } else {
                // Mouse button was released outside the terminal bounds — finalize & copy if enabled.
                self.pressed_button = None;
                self.finish_selection(cx);
                cx.notify();
            }
        } else if self.state.mouse_tracking() && !ev.modifiers.shift {
            let btn = ev
                .pressed_button
                .or(self.pressed_button)
                .map(Self::ghostty_button)
                .unwrap_or(0);
            self.send_mouse_to_terminal(2, btn, &ev.modifiers, any_pressed, ev.position);
        }
    }

    fn handle_key_down(&mut self, event: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let ks = &event.keystroke;
        let platform_mod = if cfg!(target_os = "macos") {
            ks.modifiers.platform && !ks.modifiers.control && !ks.modifiers.alt
        } else {
            let ctrl_shift = ks.modifiers.control && ks.modifiers.shift && !ks.modifiers.alt;
            let alt_only = self.windows_shortcut_preset == WindowsShortcutPreset::Alt
                && ks.modifiers.alt
                && !ks.modifiers.control
                && !ks.modifiers.shift;
            ctrl_shift || alt_only
        };

        if platform_mod && ks.key.eq_ignore_ascii_case("v") {
            self.paste_from_clipboard(cx);
            cx.stop_propagation();
            return;
        }
        if platform_mod && ks.key.eq_ignore_ascii_case("c") {
            self.copy_to_clipboard(cx);
            cx.stop_propagation();
            return;
        }
        if ks.modifiers.platform {
            return;
        }

        // While an IME composition is active, let the OS IME handle plain keys (Backspace/Enter/letters).
        if self.marked_text.is_some() && !ks.modifiers.control && !ks.modifiers.alt {
            return;
        }

        let is_plain_printable = ks.key_char.as_deref().is_some_and(|s| !s.is_empty() && !s.chars().any(|c| c.is_control()))
            && !ks.modifiers.control
            && !ks.modifiers.alt
            && !ks.key.eq_ignore_ascii_case("enter")
            && !ks.key.eq_ignore_ascii_case("return")
            && !ks.key.eq_ignore_ascii_case("tab")
            && !ks.key.eq_ignore_ascii_case("escape")
            && !ks.key.eq_ignore_ascii_case("backspace");
        // Plain printable keys flow through EntityInputHandler::replace_text_in_range so Chinese IME works natively!
        if is_plain_printable {
            return;
        }

        self.state.scroll_bottom();
        self.state.selection_clear();
        self.hovered_link = None;

        let (gkey, unshifted) = map_gpui_key(&ks.key);
        let mods = Self::mods_bits(&ks.modifiers);

        // Per Ghostty's key_event contract, do NOT pass control characters (`\r`, `\t`, `\x1b`,
        // `\x7f`, etc.) or macOS PUA function-key codepoints as `utf8`, and NEVER mark `Shift`
        // as consumed for functional keys (otherwise `Shift+Enter` collapses to plain `\r` instead
        // of Kitty CSI u `\x1b[13;2u` and `Shift+Tab` breaks).
        let raw_utf8 = ks.key_char.as_deref().unwrap_or("");
        let is_named_non_text = matches!(
            ks.key.to_ascii_lowercase().as_str(),
            "enter" | "return" | "tab" | "escape" | "backspace" | "delete" | "space"
        );
        let is_printable_utf8 = !raw_utf8.is_empty()
            && !raw_utf8.chars().any(|c| {
                let cp = c as u32;
                c.is_control() || (0xF700..=0xF8FF).contains(&cp)
            });
        let utf8_str = if !is_named_non_text && is_printable_utf8 {
            raw_utf8
        } else {
            ""
        };
        let consumed = if ks.modifiers.shift && !utf8_str.is_empty() && !ks.modifiers.control && !ks.modifiers.alt {
            1 << 0
        } else {
            0
        };

        if gkey != 0 {
            if let Some(encoded) = self.state.encode_key(gkey, mods, consumed, utf8_str, unshifted) {
                // In Kitty keyboard mode (`\x1b[13;2u`) and modifyOtherKeys (`\x1b[27;2;13~`),
                // libghostty-vt already encodes Shift+Enter distinctly. When a program/shell has
                // neither mode active and Ghostty falls back to plain `\r`, emit `\x1b\r` so
                // coding agents (Claude Code, OpenCode, Codex, Antigravity) still insert a newline.
                let is_shift_enter = ks.modifiers.shift
                    && !ks.modifiers.control
                    && !ks.modifiers.alt
                    && !ks.modifiers.platform
                    && (ks.key.eq_ignore_ascii_case("enter") || ks.key.eq_ignore_ascii_case("return"));
                self.ensure_size_ownership_on_input(cx);
                if is_shift_enter && encoded == b"\r" {
                    self.send_bytes(b"\x1b\r");
                } else {
                    self.send_bytes(&encoded);
                }
                cx.stop_propagation();
                return;
            }
        }

        if !utf8_str.is_empty() && !ks.modifiers.control && !ks.modifiers.alt {
            self.ensure_size_ownership_on_input(cx);
            self.send_bytes(utf8_str.as_bytes());
            cx.stop_propagation();
        }
    }

    fn handle_scroll(&mut self, event: &ScrollEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let (dx, dy) = match event.delta {
            ScrollDelta::Lines(pt) => (pt.x, pt.y),
            ScrollDelta::Pixels(pt) => (f32::from(pt.x), f32::from(pt.y)),
        };
        let is_gesture_boundary = matches!(
            event.touch_phase,
            gpui::TouchPhase::Started | gpui::TouchPhase::Ended | gpui::TouchPhase::Cancelled
        );
        // Never swallow horizontal two-finger swipes (or Shift+wheel when not mouse-tracking)
        // so parent horizontal pagers (e.g. Phone Mode) receive continuous trackpad gestures.
        let is_horizontal_swipe = (dx.abs() > dy.abs() * 1.15 && dx.abs() > 0.1)
            || (event.modifiers.shift
                && dy.abs() > 0.0
                && dx.abs() < 0.1
                && !self.state.mouse_tracking());
        if is_horizontal_swipe {
            return;
        }
        // Only stop propagation on vertical scrolling; let Started/Ended/Cancelled boundaries
        // bubble so parent trackpad gesture recognizers always see touch begin & finger lift.
        if !is_gesture_boundary {
            cx.stop_propagation();
        } else if dy.abs() < 0.01 {
            return;
        }
        let line_h = self.metrics.cell_h.max(self.font_size * 1.4).max(12.0);
        // In GPUI: positive delta.y = scroll up (into history / wheel up), negative = scroll down.
        // Ghostty & Rex wheel both use: negative = scroll up, positive = scroll down.
        let delta_lines: f32 = match event.delta {
            ScrollDelta::Lines(pt) => -pt.y * 3.0,
            ScrollDelta::Pixels(pt) => -f32::from(pt.y) / line_h,
        };
        self.scroll_accum += delta_lines;
        let whole = self.scroll_accum.trunc() as i32;
        if whole == 0 {
            return;
        }
        self.scroll_accum -= whole as f32;

        if self.state.mouse_tracking() {
            // Encode genuine mouse wheel events (button 4 = wheel up, button 5 = wheel down)
            // directly via libghostty-vt so both Rex and herdr-core TUIs (Claude Code, OpenCode,
            // Codex, tmux, vim, htop, terminal-browser) receive native SGR/X10/pixel wheel sequences
            // instead of synthesized arrow keys.
            let btn = if whole < 0 { 4 } else { 5 };
            let count = whole.unsigned_abs().min(8);
            for _ in 0..count {
                self.send_mouse_to_terminal(0, btn, &event.modifiers, false, event.position);
            }
        } else if self.state.is_alt_screen() {
            let (_, _, col, row) = self.metrics.hit_test(event.position);
            let step = if whole < 0 { -1 } else { 1 };
            let count = whole.unsigned_abs().min(8);
            for _ in 0..count {
                self.backend.send(HostCommand::WheelBlock {
                    host_id: self.host_id.clone(),
                    session_id: self.session_id.clone(),
                    block_id: self.block_id.clone(),
                    x: col,
                    y: row,
                    delta_y: step,
                });
            }
        } else {
            self.hovered_link = None;
            self.state.scroll_delta(whole);
            if self.selecting {
                let pos = self.drag_pointer_pos.unwrap_or(event.position);
                let (_, _, col, row) = self.metrics.hit_test(pos);
                let abs_row = row.saturating_add(self.metrics.row_start);
                self.state.selection_update(col, abs_row);
            }
            cx.notify();
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn sync_size_with_rex(
        &mut self,
        cols: u16,
        rows: u16,
        cell_w: u32,
        cell_h: u32,
        is_live: bool,
        is_window_active: bool,
        stream_gen: u64,
        frame_cols: u16,
        frame_rows: u16,
        cx: &mut Context<Self>,
    ) {
        if cols < 4 || rows < 2 {
            return;
        }
        self.state.set_desired_size(cols, rows);
        self.state.set_desired_cell_px(cell_w, cell_h);

        // Respect another peer's active size ownership instead of fighting over ResizeBlock on
        // window activation, tab switches, or reconnects (which causes cross-DPI ping-pong and
        // ratchets `terminal-browser`'s `followCellZoom()` to 500%). Clicking the pane or the
        // "Take over" pill explicitly transfers ownership.
        if self.peer_owner.is_some() {
            self.was_live = is_live;
            self.was_window_active = is_window_active;
            self.last_stream_gen = stream_gen;
            self.last_sent_size = None;
            self.pending_resize = None;
            self.resize_task = None;
            return;
        }

        let size_differs = (frame_cols, frame_rows) != (cols, rows);
        let became_live = is_live && !self.was_live && (size_differs || self.last_sent_size.is_none());
        let stream_reset = stream_gen != self.last_stream_gen && size_differs;
        let window_activated = is_window_active && !self.was_window_active && size_differs;
        if became_live || stream_reset || window_activated {
            self.invalidate_size();
        }
        self.was_live = is_live;
        self.was_window_active = is_window_active;
        self.last_stream_gen = stream_gen;

        if !is_live {
            return;
        }
        if self.last_sent_size == Some((cols, rows, cell_w, cell_h)) {
            self.pending_resize = None;
            self.resize_task = None;
            return;
        }

        // Send immediately on first fit / tab switch / reconnect / activation so there is zero lag.
        if self.last_sent_size.is_none() {
            self.last_sent_size = Some((cols, rows, cell_w, cell_h));
            self.pending_resize = None;
            self.resize_task = None;
            self.backend.send(HostCommand::ResizeBlock {
                host_id: self.host_id.clone(),
                session_id: self.session_id.clone(),
                block_id: self.block_id.clone(),
                cols,
                rows,
                cell_w,
                cell_h,
            });
            return;
        }

        // Debounce continuous size changes (window drag-resize, pane enter/zoom animation)
        // so we don't flood the remote PTY or SSH tunnel with intermediate SIGWINCHs.
        if self.pending_resize == Some((cols, rows, cell_w, cell_h)) && self.resize_task.is_some() {
            return;
        }
        self.pending_resize = Some((cols, rows, cell_w, cell_h));
        self.resize_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(160)).await;
            let _ = this.update(cx, |view, _| {
                if let Some((c, r, cw, ch)) = view.pending_resize.take() {
                    view.resize_task = None;
                    if view.last_sent_size != Some((c, r, cw, ch)) {
                        view.last_sent_size = Some((c, r, cw, ch));
                        view.backend.send(HostCommand::ResizeBlock {
                            host_id: view.host_id.clone(),
                            session_id: view.session_id.clone(),
                            block_id: view.block_id.clone(),
                            cols: c,
                            rows: r,
                            cell_w: cw,
                            cell_h: ch,
                        });
                    }
                }
            });
        }));
    }

    /// Resolve (or upload & cache) a GPUI `RenderImage` for each visible Kitty Graphics placement
    /// from the pre-snapshotted BGRA buffers attached to `frame`, explicitly evicting unused
    /// textures from GPUI's GPU sprite atlas so high-FPS image streams never leak VRAM or flash
    /// black when `libghostty-vt` replaces the same `image_id` on the next animation frame.
    fn resolve_kitty_images(
        &mut self,
        frame: &crate::vt::RenderedFrame,
        window: &mut Window,
    ) -> Vec<(RettyImagePlacement, Arc<RenderImage>)> {
        let placements = &frame.images;
        if placements.is_empty() {
            if !self.kitty_cache.is_empty() {
                for (_, stale) in self.kitty_cache.drain() {
                    let _ = window.drop_image(stale);
                }
            }
            return Vec::new();
        }

        let mut out = Vec::with_capacity(placements.len());
        let mut resolved_keys: HashSet<(u32, u64)> = HashSet::with_capacity(placements.len());
        for &p in placements {
            let key = (p.image_id, p.generation);
            let img = if let Some(cached) = self.kitty_cache.get(&key) {
                cached.clone()
            } else if let Some(snap) = frame.kitty_images.get(&key) {
                if let Some(buf) = image::RgbaImage::from_raw(snap.width, snap.height, snap.bgra.clone()) {
                    let img_frame = image::Frame::new(buf);
                    let ri = Arc::new(RenderImage::new(SmallVec::from_elem(img_frame, 1)));
                    self.kitty_cache.insert(key, ri.clone());
                    ri
                } else {
                    continue;
                }
            } else if let Some((w, h, bgra_bytes)) = self.state.copy_kitty_bgra(p.image_id) {
                if let Some(buf) = image::RgbaImage::from_raw(w, h, bgra_bytes) {
                    let img_frame = image::Frame::new(buf);
                    let ri = Arc::new(RenderImage::new(SmallVec::from_elem(img_frame, 1)));
                    self.kitty_cache.insert(key, ri.clone());
                    ri
                } else {
                    continue;
                }
            } else {
                continue;
            };
            resolved_keys.insert(key);
            out.push((p, img));
        }

        // Only evict stale textures when we successfully resolved at least one image; otherwise
        // keep any previously cached frame intact as a fallback so the pane never flashes black.
        if !out.is_empty() {
            let stale_keys: Vec<(u32, u64)> = self
                .kitty_cache
                .keys()
                .copied()
                .filter(|k| !resolved_keys.contains(k))
                .collect();
            for key in stale_keys {
                if let Some(stale) = self.kitty_cache.remove(&key) {
                    let _ = window.drop_image(stale);
                }
            }
        } else if !self.kitty_cache.is_empty() {
            if let Some((_, fallback)) = self.kitty_cache.iter().next() {
                out.push((placements[0], fallback.clone()));
            }
        }
        out
    }
}

impl gpui::EventEmitter<TerminalViewEvent> for TerminalView {}

impl Focusable for TerminalView {
    fn focus_handle(&self, _cx: &gpui::App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl EntityInputHandler for TerminalView {
    fn text_for_range(
        &mut self,
        _range: Range<usize>,
        _adjusted_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        self.marked_text.clone()
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let len = self.marked_text.as_deref().map(|s| s.encode_utf16().count()).unwrap_or(0);
        Some(UTF16Selection {
            range: len..len,
            reversed: false,
        })
    }

    fn marked_text_range(&self, _window: &mut Window, _cx: &mut Context<Self>) -> Option<Range<usize>> {
        self.marked_text.as_deref().map(|s| 0..s.encode_utf16().count())
    }

    fn unmark_text(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if self.marked_text.take().is_some() {
            cx.notify();
        }
    }

    fn replace_text_in_range(
        &mut self,
        _range: Option<Range<usize>>,
        text: &str,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.marked_text = None;
        if !text.is_empty() {
            self.ensure_size_ownership_on_input(cx);
            self.state.scroll_bottom();
            self.state.selection_clear();
            self.send_bytes(text.as_bytes());
        }
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _range: Option<Range<usize>>,
        new_text: &str,
        _new_selected_range: Option<Range<usize>>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.marked_text = if new_text.is_empty() {
            None
        } else {
            Some(new_text.to_string())
        };
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        _range_utf16: Range<usize>,
        _element_bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let frame = self.state.snapshot_frame();
        let ox = self.metrics.origin_x + self.metrics.pad_x;
        let oy = self.metrics.origin_y + self.metrics.pad_y;
        let cw = self.metrics.cell_w.max(8.0);
        let ch = self.metrics.cell_h.max(16.0);
        let cx_px = ox + frame.cursor_x as f32 * cw;
        let cy_px = oy + frame.cursor_y.saturating_sub(self.metrics.row_start) as f32 * ch;
        let is_wide = frame
            .cell(frame.cursor_x, frame.cursor_y)
            .is_some_and(|c| (c.flags & RETTY_FLAG_WIDE) != 0);
        let cursor_w = if is_wide { cw * 2.0 } else { cw };
        Some(bounds(point(px(cx_px), px(cy_px)), size(px(cursor_w), px(ch))))
    }

    fn character_index_for_point(
        &mut self,
        _point: Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        Some(0)
    }
}

impl Render for TerminalView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let frame = self.state.snapshot_frame();
        let frame_for_prepaint = Arc::clone(&frame);
        let frame_gen = self.state.frame_gen();
        let kitty_draw = self.resolve_kitty_images(&frame, window);
        let status = self.state.status();
        let upload_status = self.state.upload_status();
        let stream_gen = self.state.stream_gen();
        let is_live = status == StreamStatus::Live;
        let font_size = px(self.font_size);
        let theme = self.theme;
        let window_active = window.is_window_active();
        let is_focused = window_active && (self.focus_handle.is_focused(window) || self.focused_pane);
        let scrolled_back = !frame.viewport_active && frame.scrollback_rows > 0;
        let show_scrollbar = frame.scrollback_rows > 0 && !frame.is_alt_screen;
        let frame_sb_rows = frame.scrollback_rows;
        let frame_vp_offset = frame.viewport_offset;
        let frame_rows = frame.rows;
        let scrollbar_dragging = self.scrollbar_dragging;
        let hovered_link = self.hovered_link.clone();
        let hovered_link_for_paint = hovered_link.clone();
        let selection = frame.selection;
        let marked_text = self.marked_text.clone();
        let focus_handle_for_ime = self.focus_handle.clone();
        let entity = cx.entity().clone();
        let entity_for_paint = entity.clone();

        let cjk_fallbacks = if cfg!(target_os = "macos") {
            FontFallbacks::from_fonts(vec![
                "Menlo".into(),
                "SF Mono".into(),
                "PingFang SC".into(),
                "Hiragino Sans GB".into(),
                "Apple Color Emoji".into(),
            ])
        } else if cfg!(target_os = "windows") {
            FontFallbacks::from_fonts(vec![
                "Cascadia Mono".into(),
                "Consolas".into(),
                "Microsoft YaHei UI".into(),
                "SimSun".into(),
                "Segoe UI Emoji".into(),
            ])
        } else {
            // Put real Linux monospace fonts FIRST before CJK/Emoji so Latin/ASCII/box-drawing
            // glyphs NEVER fall back to a proportional CJK sans font!
            FontFallbacks::from_fonts(vec![
                "Noto Sans Mono".into(),
                "Fira Code".into(),
                "Hack".into(),
                "DejaVu Sans Mono".into(),
                "Liberation Mono".into(),
                "Adwaita Mono".into(),
                "Symbols Nerd Font Mono".into(),
                "Noto Sans Mono CJK SC".into(),
                "Noto Sans CJK SC".into(),
                "Noto Color Emoji".into(),
            ])
        };

        let effective_family = resolve_effective_mono_font(&self.font_family, window);
        let base_font = Font {
            family: effective_family,
            features: gpui::FontFeatures::default(),
            fallbacks: Some(cjk_fallbacks),
            weight: FontWeight::NORMAL,
            style: FontStyle::Normal,
        };

        let lang = self.lang;
        let phys_cell_w = (self.metrics.cell_w * self.metrics.scale_factor.max(1.0)).round().max(1.0) as u32;
        let phys_cell_h = (self.metrics.cell_h * self.metrics.scale_factor.max(1.0)).round().max(1.0) as u32;
        let size_mismatch = is_live
            && self.metrics.fit_cols >= 4
            && self.metrics.fit_rows >= 2
            && self.pending_resize.is_none()
            && (frame.cols != self.metrics.fit_cols
                || frame.rows != self.metrics.fit_rows
                || (self.peer_owner.is_some()
                    && frame.cell_width_px > 0
                    && frame.cell_height_px > 0
                    && (frame.cell_width_px != phys_cell_w || frame.cell_height_px != phys_cell_h)));
        let mismatch_cols = frame.cols;
        let mismatch_rows = frame.rows;
        let pill_bg = if theme.dark {
            rgba((theme.sidebar_active << 8) | 0xEB)
        } else {
            rgba((theme.sidebar_hover << 8) | 0xEC)
        };
        let pill_hover_bg = if theme.dark {
            rgb(theme.sidebar_hover)
        } else {
            rgb(theme.sidebar_active)
        };

        div()
            .id(SharedString::from(format!("term-{}-{}", self.host_id, self.block_id)))
            .relative()
            .size_full()
            .when(hovered_link.is_some(), |el| el.cursor_pointer())
            .track_focus(&self.focus_handle)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, ev, w, cx| this.handle_mouse_down(MouseButton::Left, ev, w, cx)),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, ev, w, cx| this.handle_mouse_down(MouseButton::Right, ev, w, cx)),
            )
            .on_mouse_down(
                MouseButton::Middle,
                cx.listener(|this, ev, w, cx| this.handle_mouse_down(MouseButton::Middle, ev, w, cx)),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, ev, w, cx| this.handle_mouse_up(MouseButton::Left, ev, w, cx)),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, ev, w, cx| this.handle_mouse_up(MouseButton::Left, ev, w, cx)),
            )
            .on_mouse_up(
                MouseButton::Right,
                cx.listener(|this, ev, w, cx| this.handle_mouse_up(MouseButton::Right, ev, w, cx)),
            )
            .on_mouse_up(
                MouseButton::Middle,
                cx.listener(|this, ev, w, cx| this.handle_mouse_up(MouseButton::Middle, ev, w, cx)),
            )
            .on_mouse_move(cx.listener(Self::handle_mouse_move))
            .on_key_down(cx.listener(Self::handle_key_down))
            .on_scroll(cx.listener(Self::handle_scroll))
            .drag_over::<ExternalPaths>(move |style, _, _, _| {
                style.bg(rgba((theme.accent << 8) | 0x12))
            })
            .child(
                canvas(
                    move |canvas_bounds: Bounds<Pixels>, window: &mut Window, cx: &mut gpui::App| {
                        let font_size_bits = f32::from(font_size).to_bits();
                        let cached_cell_w = entity.read(cx).cell_w_cache.as_ref().and_then(|(fam, bits, w)| {
                            (*bits == font_size_bits && fam == &base_font.family).then_some(*w)
                        });
                        let cell_w = if let Some(w) = cached_cell_w {
                            w
                        } else {
                            let sample = window.text_system().shape_line(
                                "MMMMMMMMMMMMMMMM".into(),
                                font_size,
                                &[TextRun {
                                    len: 16,
                                    font: base_font.clone(),
                                    color: rgb(theme.term_fg).into(),
                                    background_color: None,
                                    underline: None,
                                    strikethrough: None,
                                }],
                                None,
                            );
                            (f32::from(sample.width) / 16.0).max(6.0)
                        };
                        let cell_h = (f32::from(font_size) * 1.40).ceil().max(12.0);
                        let pad_x = if cfg!(target_os = "macos") { 9.0f32 } else { 6.0f32 };
                        let pad_y = if cfg!(target_os = "macos") { 3.0f32 } else { 2.0f32 };
                        let avail_w = (f32::from(canvas_bounds.size.width) - pad_x * 2.0).max(cell_w);
                        let avail_h = (f32::from(canvas_bounds.size.height) - pad_y * 2.0).max(cell_h);
                        let fit_cols = (avail_w / cell_w).floor().clamp(4.0, 400.0) as u16;
                        let fit_rows = (avail_h / cell_h).floor().clamp(2.0, 200.0) as u16;
                        let extra_x = (avail_w - fit_cols as f32 * cell_w).max(0.0);
                        let eff_pad_x = pad_x + (extra_x * 0.5).floor();
                        let row_start = if frame_for_prepaint.viewport_active && frame_for_prepaint.rows > fit_rows && frame_for_prepaint.cursor_y >= fit_rows {
                            (frame_for_prepaint.cursor_y + 1).saturating_sub(fit_rows)
                        } else {
                            0
                        };

                        let scale_factor = window.scale_factor().max(1.0);
                        let phys_cell_w = (cell_w * scale_factor).round().max(1.0) as u32;
                        let phys_cell_h = (cell_h * scale_factor).round().max(1.0) as u32;
                        let m = CanvasMetrics {
                            origin_x: f32::from(canvas_bounds.origin.x),
                            origin_y: f32::from(canvas_bounds.origin.y),
                            canvas_height: f32::from(canvas_bounds.size.height),
                            cell_w,
                            cell_h,
                            scale_factor,
                            pad_x: eff_pad_x,
                            pad_y,
                            fit_cols,
                            fit_rows,
                            row_start,
                        };
                        let visible_cols = frame_for_prepaint.cols.min(fit_cols);
                        let row_end = frame_for_prepaint.rows.min(row_start.saturating_add(fit_rows));
                        let cache_key = ShapedTextCacheKey {
                            frame_gen,
                            font_family: base_font.family.clone(),
                            font_size_bits,
                            cell_w_bits: cell_w.to_bits(),
                            visible_cols,
                            row_start,
                            row_end,
                            default_fg: frame_for_prepaint.default_fg,
                            default_bg: frame_for_prepaint.default_bg,
                        };
                        let cached_runs = entity
                            .read(cx)
                            .shaped_text_cache
                            .as_ref()
                            .filter(|c| c.key == cache_key)
                            .map(|c| Arc::clone(&c.runs));
                        let shaped_runs = if let Some(runs) = cached_runs {
                            runs
                        } else {
                            let default_fg = rgb(frame_for_prepaint.default_fg);
                            let default_bg = rgb(frame_for_prepaint.default_bg);
                            let mut runs_out: Vec<CachedShapedRun> =
                                Vec::with_capacity((row_end.saturating_sub(row_start)) as usize);
                            let mut seg_text = String::with_capacity(visible_cols as usize + 16);
                            let mut seg_runs: Vec<TextRun> = Vec::with_capacity(16);

                            for row in row_start..row_end {
                                let row_offset = row - row_start;
                                let mut col = 0u16;
                                while col < visible_cols {
                                    let Some(cell) = frame_for_prepaint.cell(col, row) else { break };
                                    if (cell.flags & RETTY_FLAG_SPACER_TAIL) != 0 {
                                        col += 1;
                                        continue;
                                    }
                                    if (cell.flags & RETTY_FLAG_WIDE) != 0 {
                                        let invisible = (cell.flags & RETTY_FLAG_INVISIBLE) != 0;
                                        let s = if invisible { "" } else { frame_for_prepaint.cell_str(cell) };
                                        if !s.is_empty() {
                                            let run = make_text_run(cell, s.len(), &base_font, default_fg, default_bg);
                                            let shaped = window.text_system().shape_line(
                                                SharedString::from(s.to_string()),
                                                font_size,
                                                &[run],
                                                None,
                                            );
                                            runs_out.push(CachedShapedRun {
                                                col,
                                                row_offset,
                                                line: shaped,
                                            });
                                        }
                                        col += 2;
                                        continue;
                                    }

                                    let start_col = col;
                                    seg_text.clear();
                                    seg_runs.clear();
                                    let mut has_visible = false;

                                    while col < visible_cols {
                                        let Some(c) = frame_for_prepaint.cell(col, row) else { break };
                                        if (c.flags & (RETTY_FLAG_WIDE | RETTY_FLAG_SPACER_TAIL)) != 0 {
                                            break;
                                        }
                                        let invisible = (c.flags & RETTY_FLAG_INVISIBLE) != 0;
                                        let s = if invisible { "" } else { frame_for_prepaint.cell_str(c) };
                                        let start_len = seg_text.len();
                                        if s.is_empty() {
                                            seg_text.push(' ');
                                        } else {
                                            has_visible = true;
                                            seg_text.push_str(s);
                                        }
                                        let byte_len = seg_text.len() - start_len;
                                        let run = make_text_run(c, byte_len, &base_font, default_fg, default_bg);
                                        if let Some(last) = seg_runs.last_mut() {
                                            if last.color == run.color
                                                && last.font.weight == run.font.weight
                                                && last.font.style == run.font.style
                                                && last.underline == run.underline
                                                && last.strikethrough == run.strikethrough
                                            {
                                                last.len += byte_len;
                                                col += 1;
                                                continue;
                                            }
                                        }
                                        seg_runs.push(run);
                                        col += 1;
                                    }

                                    if has_visible && !seg_text.is_empty() {
                                        let shaped = window.text_system().shape_line(
                                            SharedString::from(seg_text.clone()),
                                            font_size,
                                            &seg_runs,
                                            Some(px(cell_w)),
                                        );
                                        runs_out.push(CachedShapedRun {
                                            col: start_col,
                                            row_offset,
                                            line: shaped,
                                        });
                                    }
                                }
                            }
                            let arc_runs = Arc::new(runs_out);
                            let cache_entry = ShapedTextCache {
                                key: cache_key,
                                runs: Arc::clone(&arc_runs),
                            };
                            entity.update(cx, |view, _| {
                                view.shaped_text_cache = Some(cache_entry);
                            });
                            arc_runs
                        };
                        entity.update(cx, |view, cx| {
                            if cached_cell_w.is_none() {
                                view.cell_w_cache = Some((base_font.family.clone(), font_size_bits, cell_w));
                            }
                            view.metrics = m;
                            view.sync_size_with_rex(
                                fit_cols,
                                fit_rows,
                                phys_cell_w,
                                phys_cell_h,
                                is_live,
                                window_active,
                                stream_gen,
                                frame_for_prepaint.cols,
                                frame_for_prepaint.rows,
                                cx,
                            );
                        });
                        (m, base_font.clone(), shaped_runs)
                    },
                    move |canvas_bounds, (m, base_font, shaped_runs), window, cx| {
                        window.handle_input(
                            &focus_handle_for_ime,
                            ElementInputHandler::new(canvas_bounds, entity_for_paint.clone()),
                            cx,
                        );
                        let ox = m.origin_x + m.pad_x;
                        let oy = m.origin_y + m.pad_y;
                        let cell_w = m.cell_w;
                        let cell_h = m.cell_h;
                        let grid_clip = bounds(
                            point(px(m.origin_x), px((oy - 1.0).max(m.origin_y))),
                            size(
                                canvas_bounds.size.width,
                                px(m.fit_rows as f32 * cell_h + 2.0),
                            ),
                        )
                        .intersect(&canvas_bounds);
                        window.with_content_mask(Some(ContentMask { bounds: grid_clip }), |window| {
                            let default_fg = rgb(frame.default_fg);
                            let visible_cols = frame.cols.min(m.fit_cols);
                            let row_start = m.row_start;
                            let row_end = frame.rows.min(row_start.saturating_add(m.fit_rows));

                            // 0. Kitty Graphics BELOW_BACKGROUND (layer 0)
                            paint_kitty_layer(
                                &kitty_draw,
                                0,
                                ox,
                                oy,
                                cell_w,
                                cell_h,
                                frame.cell_width_px,
                                frame.cell_height_px,
                                row_start,
                                window,
                            );

                            // 1. Per-cell custom / inverse backgrounds (run-merged)
                            for row in row_start..row_end {
                                let y = oy + (row - row_start) as f32 * cell_h;
                                let mut col = 0u16;
                                while col < visible_cols {
                                    let Some(cell) = frame.cell(col, row) else { break };
                                    let Some(bg_color) = cell_bg_color(cell, default_fg) else {
                                        col += 1;
                                        continue;
                                    };
                                    let start_col = col;
                                    col += 1;
                                    while col < visible_cols {
                                        let Some(next) = frame.cell(col, row) else { break };
                                        if cell_bg_color(next, default_fg) == Some(bg_color) {
                                            col += 1;
                                        } else {
                                            break;
                                        }
                                    }
                                    window.paint_quad(fill(
                                        bounds(
                                            point(px(ox + start_col as f32 * cell_w), px(y)),
                                            size(px((col - start_col) as f32 * cell_w), px(cell_h)),
                                        ),
                                        bg_color,
                                    ));
                                }
                            }

                            // 1b. Kitty Graphics BELOW_TEXT (layer 1)
                            paint_kitty_layer(
                                &kitty_draw,
                                1,
                                ox,
                                oy,
                                cell_w,
                                cell_h,
                                frame.cell_width_px,
                                frame.cell_height_px,
                                row_start,
                                window,
                            );

                            // 1c. Search match highlights (current match vivid amber, others soft yellow)
                            if row_end > row_start && !frame.search_matches.is_empty() {
                                let other_bg: Hsla = if theme.dark {
                                    rgba(0xF59E0B_44).into()
                                } else {
                                    rgba(0xEAB308_55).into()
                                };
                                let selected_bg: Hsla = if theme.dark {
                                    rgba(0xF59E0B_A8).into()
                                } else {
                                    rgba(0xF59E0B_99).into()
                                };
                                for m in &frame.search_matches {
                                    let bg = if m.is_selected != 0 { selected_bg } else { other_bg };
                                    for row in m.start_row.max(row_start)..=m.end_row.min(row_end.saturating_sub(1)) {
                                        let c0 = if row == m.start_row { m.start_col } else { 0 };
                                        let c1 = if row == m.end_row {
                                            m.end_col.min(visible_cols.saturating_sub(1))
                                        } else {
                                            visible_cols.saturating_sub(1)
                                        };
                                        if c1 >= c0 {
                                            let y = oy + (row - row_start) as f32 * cell_h;
                                            window.paint_quad(fill(
                                                bounds(
                                                    point(px(ox + c0 as f32 * cell_w), px(y)),
                                                    size(px((c1 - c0 + 1) as f32 * cell_w), px(cell_h)),
                                                ),
                                                bg,
                                            ));
                                        }
                                    }
                                }
                            }

                            // 1d. Drag / multi-click text selection highlight (scrollback-pinned via libghostty-vt)
                            if row_end > row_start {
                                if let Some((a, b)) = selection {
                                    let ((sc, sr), (ec, er)) = if (a.1, a.0) <= (b.1, b.0) { (a, b) } else { (b, a) };
                                    let sel_color: Hsla = rgba((theme.accent << 8) | 0x44).into();
                                    for row in sr.max(row_start)..=er.min(row_end.saturating_sub(1)) {
                                        let c0 = if row == sr { sc } else { 0 };
                                        let c1 = if row == er {
                                            ec.min(visible_cols.saturating_sub(1))
                                        } else {
                                            visible_cols.saturating_sub(1)
                                        };
                                        if c1 >= c0 {
                                            let y = oy + (row - row_start) as f32 * cell_h;
                                            window.paint_quad(fill(
                                                bounds(
                                                    point(px(ox + c0 as f32 * cell_w), px(y)),
                                                    size(px((c1 - c0 + 1) as f32 * cell_w), px(cell_h)),
                                                ),
                                                sel_color,
                                            ));
                                        }
                                    }
                                }
                            }

                            // 2. Cached shaped text runs (zero HarfBuzz/CoreText re-shaping on unchanged frames)
                            for run in shaped_runs.iter() {
                                let _ = run.line.paint(
                                    point(
                                        px(ox + run.col as f32 * cell_w),
                                        px(oy + run.row_offset as f32 * cell_h),
                                    ),
                                    px(cell_h),
                                    TextAlign::Left,
                                    None,
                                    window,
                                    cx,
                                );
                            }

                            // 2b. Kitty Graphics ABOVE_TEXT (layer 2)
                            paint_kitty_layer(
                                &kitty_draw,
                                2,
                                ox,
                                oy,
                                cell_w,
                                cell_h,
                                frame.cell_width_px,
                                frame.cell_height_px,
                                row_start,
                                window,
                            );

                            // 2c. Cmd/Ctrl-hovered hyperlink underline
                            if let Some(ref link) = hovered_link_for_paint {
                                if link.row >= row_start && link.row < row_end {
                                    let c0 = link.col_start.min(visible_cols.saturating_sub(1));
                                    let c1 = link.col_end.min(visible_cols.saturating_sub(1));
                                    if c1 >= c0 {
                                        let y = oy + (link.row - row_start) as f32 * cell_h + cell_h - 1.5;
                                        window.paint_quad(fill(
                                            bounds(
                                                point(px(ox + c0 as f32 * cell_w), px(y)),
                                                size(px((c1 - c0 + 1) as f32 * cell_w), px(1.5)),
                                            ),
                                            rgb(theme.accent),
                                        ));
                                    }
                                }
                            }

                            // 3. Cursor + live IME preedit overlay
                            if frame.cursor_visible
                                && frame.cursor_x < visible_cols
                                && frame.cursor_y >= row_start
                                && frame.cursor_y < row_end
                            {
                                let cx_px = ox + frame.cursor_x as f32 * cell_w;
                                let cy_px = oy + (frame.cursor_y - row_start) as f32 * cell_h;
                                let cursor_is_wide = frame
                                    .cell(frame.cursor_x, frame.cursor_y)
                                    .is_some_and(|c| (c.flags & RETTY_FLAG_WIDE) != 0)
                                    && frame.cursor_x.saturating_add(1) < visible_cols;
                                let cursor_w = if cursor_is_wide { cell_w * 2.0 } else { cell_w };
                                let block_rect = bounds(point(px(cx_px), px(cy_px)), size(px(cursor_w), px(cell_h)));
                                if let Some(ref preedit) = marked_text {
                                    let run = TextRun {
                                        len: preedit.len(),
                                        font: base_font.clone(),
                                        color: default_fg.into(),
                                        background_color: Some(rgb(theme.sidebar_active).into()),
                                        underline: Some(UnderlineStyle {
                                            thickness: px(1.5),
                                            color: Some(rgb(theme.accent).into()),
                                            wavy: false,
                                        }),
                                        strikethrough: None,
                                    };
                                    let shaped = window.text_system().shape_line(
                                        SharedString::from(preedit.clone()),
                                        font_size,
                                        &[run],
                                        None,
                                    );
                                    let _ = shaped.paint(
                                        point(px(cx_px), px(cy_px)),
                                        px(cell_h),
                                        TextAlign::Left,
                                        None,
                                        window,
                                        cx,
                                    );
                                } else if !is_focused || frame.cursor_style == 3 {
                                    let outline_color: Hsla = rgba((frame.cursor_rgb << 8) | 0xD8).into();
                                    window.paint_quad(outline(block_rect, outline_color, BorderStyle::Solid));
                                } else {
                                    let cursor_color: Hsla = rgba((frame.cursor_rgb << 8) | 0xCC).into();
                                    let rect = match frame.cursor_style {
                                        0 => bounds(point(px(cx_px), px(cy_px + 1.0)), size(px(2.0), px(cell_h - 2.0))),
                                        2 => bounds(point(px(cx_px), px(cy_px + cell_h - 2.0)), size(px(cursor_w), px(2.0))),
                                        _ => block_rect,
                                    };
                                    window.paint_quad(fill(rect, cursor_color));
                                }
                            }
                        });
                    },
                )
                .size_full(),
            )
            .when(status != StreamStatus::Live, |el| {
                let msg = match &status {
                    StreamStatus::Connecting => lang.pick("Connecting…", "正在连接…").to_string(),
                    StreamStatus::Reconnecting(d) => {
                        if lang == Lang::Zh {
                            format!("正在重连（{d}）…")
                        } else {
                            format!("Reconnecting ({d})…")
                        }
                    }
                    StreamStatus::Ended => lang.pick("Pane closed", "窗格已关闭").to_string(),
                    StreamStatus::Failed(d) => {
                        if lang == Lang::Zh {
                            format!("数据流失败：{d}")
                        } else {
                            format!("Stream failed: {d}")
                        }
                    }
                    StreamStatus::Live => String::new(),
                };
                el.child(
                    div()
                        .absolute()
                        .top(px(8.0))
                        .right(px(12.0))
                        .px(px(10.0))
                        .py(px(4.0))
                        .rounded(px(8.0))
                        .bg(rgba((theme.sidebar_active << 8) | 0xE0))
                        .border_1()
                        .border_color(rgb(theme.border))
                        .text_size(px(11.0))
                        .text_color(rgb(theme.text_dim))
                        .child(msg),
                )
            })
            .when_some(upload_status, |el, msg| {
                let top_offset = if status != StreamStatus::Live { 34.0 } else { 8.0 };
                el.child(
                    div()
                        .absolute()
                        .top(px(top_offset))
                        .right(px(12.0))
                        .px(px(10.0))
                        .py(px(4.0))
                        .rounded(px(8.0))
                        .bg(rgba((theme.sidebar_active << 8) | 0xE8))
                        .border_1()
                        .border_color(rgb(theme.accent))
                        .text_size(px(11.0))
                        .text_color(rgb(theme.text))
                        .child(msg),
                )
            })
            .when(size_mismatch, |el| {
                el.child(
                    div()
                        .absolute()
                        .bottom(px(10.0))
                        .left_0()
                        .right_0()
                        .flex()
                        .justify_center()
                        .child(
                            div()
                                .id(SharedString::from(format!("takeover-{}", self.block_id)))
                                .px(px(12.0))
                                .py(px(4.5))
                                .rounded(px(999.0))
                                .bg(pill_bg)
                                .border_1()
                                .border_color(rgb(theme.border_subtle))
                                .shadow_xs()
                                .cursor_pointer()
                                .hover(move |s| s.bg(pill_hover_bg))
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .on_click(cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.take_over_size(cx);
                                }))
                                .flex()
                                .items_center()
                                .gap(px(5.0))
                                .text_size(px(11.5))
                                .text_color(rgb(theme.text_dim))
                                .when_some(self.peer_owner.clone(), |row, peer| {
                                    if lang == Lang::Zh {
                                        row.child("由")
                                            .child(
                                                div()
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(rgb(theme.text))
                                                    .child(peer),
                                            )
                                            .child("接管大小")
                                    } else {
                                        row.child("Sized by")
                                            .child(
                                                div()
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(rgb(theme.text))
                                                    .child(peer),
                                            )
                                    }
                                })
                                .when(self.peer_owner.is_none(), |row| {
                                    row.child(lang.pick("Sized by another client", "由其他客户端调整大小"))
                                })
                                .child("·")
                                .child(format!("{mismatch_cols}×{mismatch_rows}"))
                                .child("·")
                                .child(
                                    div()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(rgb(theme.accent))
                                        .child(lang.pick("Take over", "接管")),
                                ),
                        ),
                )
            })
            .when_some(hovered_link, |el, link| {
                let display_url = if link.url.chars().count() > 76 {
                    let prefix: String = link.url.chars().take(73).collect();
                    format!("{prefix}…")
                } else {
                    link.url.clone()
                };
                let prefix_badge = match link.kind {
                    HoveredLinkKind::Url => "↗",
                    HoveredLinkKind::ImageUrl | HoveredLinkKind::ImagePath => {
                        lang.pick("Preview", "预览")
                    }
                };
                el.child(
                    div()
                        .absolute()
                        .bottom(px(8.0))
                        .left(px(10.0))
                        .max_w(px(520.0))
                        .px(px(8.0))
                        .py(px(3.0))
                        .rounded(px(6.0))
                        .bg(pill_bg)
                        .border_1()
                        .border_color(rgb(theme.border_subtle))
                        .shadow_xs()
                        .text_size(px(11.0))
                        .text_color(rgb(theme.text))
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .child(format!("{prefix_badge} {display_url}")),
                )
            })
            .when(show_scrollbar, |el| {
                let m_h = self.metrics.canvas_height.max(40.0);
                let track_h = (m_h - 16.0).max(24.0);
                let sb_rows = frame_sb_rows.max(1);
                let total = sb_rows as f32 + frame_rows.max(1) as f32;
                let thumb_h = (track_h * (frame_rows.max(1) as f32 / total)).clamp(20.0, track_h);
                let scrollable = (track_h - thumb_h).max(0.0);
                let frac = (frame_vp_offset as f32 / sb_rows as f32).clamp(0.0, 1.0);
                let thumb_top = 8.0 + frac * scrollable;
                let thumb_idle = rgba((theme.text_dim << 8) | if scrollbar_dragging { 0x9C } else { 0x4C });
                let thumb_hover = rgba((theme.text_dim << 8) | 0xA8);
                el.child(
                    div()
                        .id(SharedString::from(format!("term-sb-{}", self.block_id)))
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .right(px(1.0))
                        .w(px(12.0))
                        .cursor_pointer()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                                cx.stop_propagation();
                                this.scrollbar_dragging = true;
                                this.scrub_scrollbar_to(f32::from(ev.position.y));
                                cx.notify();
                            }),
                        )
                        .child(
                            div()
                                .absolute()
                                .right(px(3.0))
                                .top(px(thumb_top))
                                .w(px(if scrollbar_dragging { 5.5 } else { 4.0 }))
                                .h(px(thumb_h))
                                .rounded(px(999.0))
                                .bg(thumb_idle)
                                .hover(move |s| s.w(px(5.5)).bg(thumb_hover)),
                        ),
                )
            })
            .when(scrolled_back, |el| {
                el.child(
                    div()
                        .id("jump-bottom")
                        .absolute()
                        .bottom(px(12.0))
                        .right(px(18.0))
                        .px(px(10.0))
                        .py(px(5.0))
                        .rounded(px(999.0))
                        .bg(rgb(theme.sidebar_active))
                        .border_1()
                        .border_color(rgb(theme.border))
                        .text_size(px(11.0))
                        .text_color(rgb(theme.text))
                        .cursor_pointer()
                        .hover(|s| s.bg(rgb(theme.accent)).text_color(rgb(0xFFFFFF)))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.state.scroll_bottom();
                            cx.notify();
                        }))
                        .child(lang.pick("↓ Bottom", "↓ 底部")),
                )
            })
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_kitty_layer(
    items: &[(RettyImagePlacement, Arc<RenderImage>)],
    layer: u8,
    ox: f32,
    oy: f32,
    cell_w: f32,
    cell_h: f32,
    vt_cell_w: u32,
    vt_cell_h: u32,
    row_start: u16,
    window: &mut Window,
) {
    // `libghostty-vt` computes Kitty placement pixel dimensions and sub-cell offsets using the
    // terminal's configured `(vt_cell_w, vt_cell_h)` (which may belong to a remote peer at a
    // different DPI, e.g. 2x macOS viewed from 1x Linux or 1.25x Windows). Converting via
    // `(cell_w / vt_cell_w, cell_h / vt_cell_h)` maps placements onto the exact local cell grid
    // across all DPIs while remaining identical to `1 / scale_factor` on the owning display.
    let inv_scale = 1.0 / window.scale_factor().max(1.0);
    let scale_x = if vt_cell_w > 0 { cell_w / vt_cell_w as f32 } else { inv_scale };
    let scale_y = if vt_cell_h > 0 { cell_h / vt_cell_h as f32 } else { inv_scale };
    for (p, img) in items {
        if p.layer != layer {
            continue;
        }
        let dest_w = p.pixel_width as f32 * scale_x;
        let dest_h = p.pixel_height as f32 * scale_y;
        let x = ox + p.viewport_col as f32 * cell_w + p.cell_offset_x as f32 * scale_x;
        let y = oy + (p.viewport_row - row_start as i32) as f32 * cell_h + p.cell_offset_y as f32 * scale_y;
        let dest = bounds(point(px(x), px(y)), size(px(dest_w), px(dest_h)));
        // Compute full image bounds aligned to source crop if a sub-rect is requested
        let img_sz = img.size(0);
        let full_w = img_sz.width.0.max(1) as f32;
        let full_h = img_sz.height.0.max(1) as f32;
        let image_bounds = if p.src_w > 0 && p.src_h > 0 && (p.src_x > 0 || p.src_y > 0 || p.src_w as f32 != full_w || p.src_h as f32 != full_h) {
            let sx = dest_w / p.src_w as f32;
            let sy = dest_h / p.src_h as f32;
            bounds(
                point(px(x - p.src_x as f32 * sx), px(y - p.src_y as f32 * sy)),
                size(px(full_w * sx), px(full_h * sy)),
            )
        } else {
            dest
        };
        let _ = window.paint_image(dest, image_bounds, Corners::default(), img.clone(), 0, false);
    }
}

#[inline]
fn cell_bg_color(cell: &crate::vt::RettyCell, default_fg: gpui::Rgba) -> Option<Hsla> {
    let inv = (cell.flags & RETTY_FLAG_INVERSE) != 0;
    if inv {
        if (cell.flags & RETTY_FLAG_FG_CUSTOM) != 0 {
            Some(rgb(cell.fg_rgb).into())
        } else {
            Some(default_fg.into())
        }
    } else if (cell.flags & RETTY_FLAG_BG_CUSTOM) != 0 {
        Some(rgb(cell.bg_rgb).into())
    } else {
        None
    }
}

#[inline]
fn make_text_run(
    cell: &crate::vt::RettyCell,
    byte_len: usize,
    base_font: &Font,
    default_fg: gpui::Rgba,
    default_bg: gpui::Rgba,
) -> TextRun {
    let inv = (cell.flags & RETTY_FLAG_INVERSE) != 0;
    let mut fg: Hsla = if inv {
        if (cell.flags & RETTY_FLAG_BG_CUSTOM) != 0 {
            rgb(cell.bg_rgb).into()
        } else {
            default_bg.into()
        }
    } else if (cell.flags & RETTY_FLAG_FG_CUSTOM) != 0 {
        rgb(cell.fg_rgb).into()
    } else {
        default_fg.into()
    };
    if (cell.flags & RETTY_FLAG_DIM) != 0 {
        fg.a *= 0.6;
    }
    let weight = if (cell.flags & RETTY_FLAG_BOLD) != 0 {
        FontWeight::BOLD
    } else {
        FontWeight::NORMAL
    };
    let style = if (cell.flags & RETTY_FLAG_ITALIC) != 0 {
        FontStyle::Italic
    } else {
        FontStyle::Normal
    };
    let underline = if (cell.flags & RETTY_FLAG_UNDERLINE) != 0 {
        Some(UnderlineStyle {
            thickness: px(1.0),
            color: Some(fg),
            wavy: false,
        })
    } else {
        None
    };
    let strikethrough = if (cell.flags & RETTY_FLAG_STRIKETHROUGH) != 0 {
        Some(StrikethroughStyle {
            thickness: px(1.0),
            color: Some(fg),
        })
    } else {
        None
    };
    TextRun {
        len: byte_len,
        font: Font {
            weight,
            style,
            ..base_font.clone()
        },
        color: fg,
        background_color: None,
        underline,
        strikethrough,
    }
}

/// Convert a GPUI clipboard image into a standard `(filename, bytes)` ready for saving or uploading.
/// TIFF / BMP images (common on macOS/Windows clipboards) are transcoded to PNG so coding agents
/// (Claude Code, OpenCode, Codex, etc.) can always inspect them natively.
pub(crate) fn normalize_clipboard_image(img: &gpui::Image) -> Option<(String, Vec<u8>)> {
    if img.bytes.is_empty() {
        return None;
    }
    let ts = crate::state::host::now_epoch_ms();
    match img.format {
        ImageFormat::Png => Some((format!("clipboard-{ts}.png"), img.bytes.clone())),
        ImageFormat::Jpeg => Some((format!("clipboard-{ts}.jpg"), img.bytes.clone())),
        ImageFormat::Webp => Some((format!("clipboard-{ts}.webp"), img.bytes.clone())),
        ImageFormat::Gif => Some((format!("clipboard-{ts}.gif"), img.bytes.clone())),
        ImageFormat::Svg => Some((format!("clipboard-{ts}.svg"), img.bytes.clone())),
        ImageFormat::Tiff | ImageFormat::Bmp | ImageFormat::Ico | ImageFormat::Pnm => {
            let decoded = match img.format {
                ImageFormat::Tiff => image::load_from_memory_with_format(&img.bytes, image::ImageFormat::Tiff),
                ImageFormat::Bmp => image::load_from_memory_with_format(&img.bytes, image::ImageFormat::Bmp),
                _ => image::load_from_memory(&img.bytes),
            }
            .or_else(|_| image::load_from_memory(&img.bytes))
            .ok()?;
            let mut png_bytes = Vec::new();
            decoded
                .write_to(&mut std::io::Cursor::new(&mut png_bytes), image::ImageFormat::Png)
                .ok()?;
            Some((format!("clipboard-{ts}.png"), png_bytes))
        }
    }
}

#[cfg(target_os = "macos")]
extern "C" {
    fn retty_macos_read_clipboard_image_png(out_bytes: *mut *mut u8, out_len: *mut usize) -> i32;
    fn retty_macos_free_bytes(ptr: *mut u8);
}

/// Read an in-memory image from the system clipboard.
///
/// Checks GPUI's `ClipboardEntry::Image` first, and on macOS falls back to reading
/// `NSPasteboard.generalPasteboard` directly so images copied alongside plain-text metadata
/// (Chrome/Safari "Copy Image", WeChat, Telegram, Preview, Snipaste, CleanShot) still paste
/// cleanly even when `gpui_platform_macos` returns only a `String` entry.
pub(crate) fn read_clipboard_image(item: &gpui::ClipboardItem) -> Option<(String, Vec<u8>)> {
    for entry in &item.entries {
        if let ClipboardEntry::Image(img) = entry {
            if let Some(res) = normalize_clipboard_image(img) {
                return Some(res);
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Some(res) = read_macos_pasteboard_image() {
            return Some(res);
        }
    }
    None
}

/// Read an image from macOS `NSPasteboard` even if `cx.read_from_clipboard()` returned `None`.
#[cfg(target_os = "macos")]
pub(crate) fn read_macos_pasteboard_image() -> Option<(String, Vec<u8>)> {
    let mut ptr: *mut u8 = std::ptr::null_mut();
    let mut len: usize = 0;
    let ok = unsafe { retty_macos_read_clipboard_image_png(&mut ptr, &mut len) };
    if ok != 0 && !ptr.is_null() && len > 0 {
        let bytes = unsafe { std::slice::from_raw_parts(ptr, len).to_vec() };
        unsafe { retty_macos_free_bytes(ptr) };
        let ts = crate::state::host::now_epoch_ms();
        return Some((format!("clipboard-{ts}.png"), bytes));
    }
    None
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn read_macos_pasteboard_image() -> Option<(String, Vec<u8>)> {
    None
}

fn map_gpui_key(key: &str) -> (u32, u32) {
    let gkey = crate::vt::ghostty_key_from_name(key);
    let lower = key.to_ascii_lowercase();
    let unshifted = match lower.as_str() {
        "enter" | "return" => 13,
        "tab" => 9,
        "escape" => 27,
        "space" => 32,
        s if s.chars().count() == 1 => s.chars().next().unwrap() as u32,
        _ => 0,
    };
    (gkey, unshifted)
}

fn classify_uri(uri: &str) -> (HoveredLinkKind, String) {
    if let Some(url) = extract_http_url(uri) {
        if is_image_extension(&url) {
            return (HoveredLinkKind::ImageUrl, url);
        }
        return (HoveredLinkKind::Url, url);
    }
    if uri.starts_with("file://") && is_image_extension(uri) {
        let path = decode_file_url_to_path(uri).unwrap_or_else(|| uri.to_string());
        (HoveredLinkKind::ImagePath, path)
    } else {
        (HoveredLinkKind::Url, uri.to_string())
    }
}

/// Detect a plain-text URL or local/remote image path covering `target_col` on `row` of `frame`,
/// accurately mapping character byte offsets back to cell columns even when wide CJK/emoji cells precede it.
fn detect_link_in_frame_row(
    frame: &crate::vt::RenderedFrame,
    row: u16,
    target_col: u16,
) -> Option<(u16, u16, String, HoveredLinkKind)> {
    let mut text = String::with_capacity(frame.cols as usize);
    let mut byte_to_col: Vec<u16> = Vec::with_capacity(frame.cols as usize);
    let mut col = 0u16;
    while col < frame.cols {
        let Some(c) = frame.cell(col, row) else { break };
        if (c.flags & RETTY_FLAG_SPACER_TAIL) != 0 {
            col += 1;
            continue;
        }
        let s = frame.cell_str(c);
        if s.is_empty() {
            text.push(' ');
            byte_to_col.push(col);
        } else {
            text.push_str(s);
            for _ in 0..s.len() {
                byte_to_col.push(col);
            }
        }
        col += if (c.flags & RETTY_FLAG_WIDE) != 0 { 2 } else { 1 };
    }
    if let Some((sc, ec, url)) = detect_url_at_col_with_map(&text, &byte_to_col, target_col) {
        let (kind, target) = classify_uri(&url);
        return Some((sc, ec, target, kind));
    }
    if let Some((sc, ec, path)) = detect_image_path_at_col_with_map(&text, &byte_to_col, target_col)
    {
        return Some((sc, ec, path, HoveredLinkKind::ImagePath));
    }
    None
}

fn detect_image_path_at_col_with_map(
    text: &str,
    byte_to_col: &[u16],
    target_col: u16,
) -> Option<(u16, u16, String)> {
    // 1. Check quoted spans ("..." or '...') first so paths containing spaces work seamlessly.
    let bytes = text.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let q = bytes[i];
        if q == b'"' || q == b'\'' {
            if let Some(rel_end) = text[i + 1..].find(q as char) {
                let inner_start = i + 1;
                let inner_end = inner_start + rel_end;
                if inner_end > inner_start {
                    let cand = text[inner_start..inner_end].trim();
                    if is_image_extension(cand) && !cand.contains("://") {
                        let sc = *byte_to_col.get(inner_start)?;
                        let ec = *byte_to_col.get(inner_end.saturating_sub(1))?;
                        if target_col >= sc && target_col <= ec {
                            return Some((sc, ec, cand.to_string()));
                        }
                    }
                }
                i = inner_end + 1;
                continue;
            }
        }
        i += 1;
    }

    // 2. Scan whitespace-delimited tokens and strip surrounding wrappers / trailing punctuation.
    let mut pos = 0usize;
    while pos < bytes.len() {
        while pos < bytes.len() && text[pos..].chars().next().unwrap().is_whitespace() {
            pos += text[pos..].chars().next().unwrap().len_utf8();
        }
        let tok_start = pos;
        while pos < bytes.len() && !text[pos..].chars().next().unwrap().is_whitespace() {
            pos += text[pos..].chars().next().unwrap().len_utf8();
        }
        let tok_end = pos;
        if tok_end <= tok_start {
            continue;
        }
        let mut s = tok_start;
        let mut e = tok_end;
        while s < e {
            let ch = text[s..e].chars().next().unwrap();
            if matches!(ch, '(' | '[' | '{' | '<' | '"' | '\'' | '`') {
                s += ch.len_utf8();
            } else {
                break;
            }
        }
        while e > s {
            let ch = text[s..e].chars().next_back().unwrap();
            if matches!(ch, ')' | ']' | '}' | '>' | '"' | '\'' | '`' | '.' | ',' | ';' | ':' | '!' | '?') {
                e -= ch.len_utf8();
            } else {
                break;
            }
        }
        if e <= s {
            continue;
        }
        let mut cand = &text[s..e];
        // Handle `path=/tmp/foo.png` or `file:/tmp/foo.png` prefix cleanly
        if let Some(eq_idx) = cand.find('=') {
            let rhs = &cand[eq_idx + 1..];
            if is_image_extension(rhs) && !rhs.contains("://") {
                s += eq_idx + 1;
                cand = rhs;
            }
        }
        if is_image_extension(cand) && !cand.contains("://") {
            let sc = *byte_to_col.get(s)?;
            let ec = *byte_to_col.get(e.saturating_sub(1))?;
            if target_col >= sc && target_col <= ec {
                return Some((sc, ec, cand.to_string()));
            }
        }
    }
    None
}

fn detect_url_at_col_with_map(
    text: &str,
    byte_to_col: &[u16],
    target_col: u16,
) -> Option<(u16, u16, String)> {
    const SCHEMES: &[&str] = &["https://", "http://", "file://", "mailto:"];
    let bytes = text.as_bytes();
    let mut search_from = 0usize;
    while search_from < text.len() {
        let mut best: Option<(usize, &str)> = None;
        for &scheme in SCHEMES {
            if let Some(rel) = text[search_from..].find(scheme) {
                let pos = search_from + rel;
                if best.is_none_or(|(b, _)| pos < b) {
                    best = Some((pos, scheme));
                }
            }
        }
        let Some((start, scheme)) = best else { break };
        // Scan until whitespace or hard delimiter
        let mut end = start + scheme.len();
        while end < bytes.len() {
            let ch = text[end..].chars().next().unwrap();
            if ch.is_whitespace()
                || matches!(ch, '<' | '>' | '"' | '\'' | '`' | '\u{0000}'..='\u{001f}')
            {
                break;
            }
            end += ch.len_utf8();
        }
        // Trim trailing sentence punctuation while preserving balanced parentheses/brackets
        while end > start + scheme.len() {
            let last = text[start..end].chars().next_back().unwrap();
            let trim = match last {
                '.' | ',' | ';' | ':' | '!' | '?' => true,
                ')' => {
                    let s = &text[start..end];
                    s.matches(')').count() > s.matches('(').count()
                }
                ']' => {
                    let s = &text[start..end];
                    s.matches(']').count() > s.matches('[').count()
                }
                '}' => {
                    let s = &text[start..end];
                    s.matches('}').count() > s.matches('{').count()
                }
                _ => false,
            };
            if trim {
                end -= last.len_utf8();
            } else {
                break;
            }
        }
        if end > start + scheme.len() {
            let candidate = &text[start..end];
            let valid_scheme = if scheme == "http://" || scheme == "https://" {
                is_http_url(candidate)
            } else {
                true
            };
            if valid_scheme {
                let sc = *byte_to_col.get(start)?;
                let ec = *byte_to_col.get(end.saturating_sub(1))?;
                if target_col >= sc && target_col <= ec {
                    return Some((sc, ec, candidate.to_string()));
                }
            }
        }
        search_from = end.max(start + 1);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn detect_ascii(line: &str, col: u16) -> Option<(u16, u16, String)> {
        let map: Vec<u16> = (0..line.len() as u16).collect();
        detect_url_at_col_with_map(line, &map, col)
    }

    #[test]
    fn detects_plain_urls_with_punctuation_and_balanced_parens() {
        let line = "Visit https://en.wikipedia.org/wiki/Rust_(programming_language).";
        let (sc, ec, url) = detect_ascii(line, 12).expect("url");
        assert_eq!(url, "https://en.wikipedia.org/wiki/Rust_(programming_language)");
        assert_eq!((sc, ec), (6, 62));

        let wrapped = "(see http://localhost:3000/api?a=1&b=2,)";
        let (_, _, url2) = detect_ascii(wrapped, 10).expect("wrapped url");
        assert_eq!(url2, "http://localhost:3000/api?a=1&b=2");

        assert!(detect_ascii(line, 2).is_none());
    }

    #[test]
    fn detects_file_and_mailto_urls() {
        let line = "open file:///tmp/report.html or mailto:dev@example.com;";
        let (_, _, u1) = detect_ascii(line, 10).expect("file url");
        assert_eq!(u1, "file:///tmp/report.html");
        let (_, _, u2) = detect_ascii(line, 36).expect("mailto url");
        assert_eq!(u2, "mailto:dev@example.com");
    }

    #[test]
    fn detects_local_remote_and_quoted_image_paths() {
        let detect_img = |line: &str, col: u16| {
            let map: Vec<u16> = (0..line.len() as u16).collect();
            detect_image_path_at_col_with_map(line, &map, col)
        };
        let (_, _, p1) = detect_img("Saved screenshot to /tmp/ui_shot.png.", 26).expect("unix path");
        // Trailing period is part of extension check; wait: check without trailing dot and with comma/parens!
        assert_eq!(p1, "/tmp/ui_shot.png");
        let (_, _, p2) = detect_img("(see ~/Desktop/demo.webp, ok)", 10).expect("tilde path");
        assert_eq!(p2, "~/Desktop/demo.webp");
        let (_, _, p3) = detect_img("output=\"C:\\Users\\zfu\\my cap.jpg\" done", 15).expect("quoted win path");
        assert_eq!(p3, "C:\\Users\\zfu\\my cap.jpg");
        assert!(detect_img("edit src/main.rs now", 8).is_none());
    }

    #[test]
    fn unwraps_cwd_prefixed_file_urls_and_ignores_placeholder_urls() {
        let gh = "https://github.com/qiudaomao/iDroid/releases/download/pr-assets/pr6376-mac-hardware-after.png";
        let wrapped = format!("file:///Users/zfu/proj/ios_proj/iDroid/{gh}");
        assert_eq!(
            classify_uri(&wrapped),
            (HoveredLinkKind::ImageUrl, gh.to_string())
        );
        let placeholder = "see https://...png in docs";
        let map: Vec<u16> = (0..placeholder.len() as u16).collect();
        assert!(detect_url_at_col_with_map(placeholder, &map, 10).is_none());
        assert!(detect_image_path_at_col_with_map(placeholder, &map, 10).is_none());
    }
}
