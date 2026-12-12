use crate::rex::data::{LiveTerminalState, StreamStatus};
use crate::state::host::{Backend, HostCommand};
use crate::ui::theme::Theme;
use crate::vt::ffi::RETTY_FLAG_WIDE;
use crate::vt::{
    RETTY_FLAG_BG_CUSTOM, RETTY_FLAG_BOLD, RETTY_FLAG_DIM, RETTY_FLAG_FG_CUSTOM,
    RETTY_FLAG_INVERSE, RETTY_FLAG_INVISIBLE, RETTY_FLAG_ITALIC, RETTY_FLAG_SPACER_TAIL,
    RETTY_FLAG_STRIKETHROUGH, RETTY_FLAG_UNDERLINE, RettyImagePlacement,
};
use gpui::{
    bounds, canvas, div, fill, outline, point, prelude::*, px, rgb, rgba, size, BorderStyle,
    Bounds, ContentMask, Context, Corners, ElementInputHandler, EntityInputHandler, FocusHandle,
    Focusable, Font, FontFallbacks, FontStyle, FontWeight, Hsla, IntoElement, KeyDownEvent,
    Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point, Render,
    RenderImage, ScrollDelta, ScrollEvent, SharedString, StrikethroughStyle, TextAlign, TextRun,
    UTF16Selection, UnderlineStyle, Window,
};
use smallvec::SmallVec;
use std::collections::HashMap;
use std::ops::Range;
use std::sync::Arc;

#[derive(Clone, Copy, Default)]
struct CanvasMetrics {
    origin_x: f32,
    origin_y: f32,
    cell_w: f32,
    cell_h: f32,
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
    pub focused_pane: bool,

    last_sent_size: Option<(u16, u16)>,
    was_live: bool,
    metrics: CanvasMetrics,
    scroll_accum: f32,
    pressed_button: Option<MouseButton>,
    selection: Option<((u16, u16), (u16, u16))>,
    selecting: bool,
    /// In-progress IME composition (e.g. Chinese Pinyin preedit), drawn underlined at the cursor.
    marked_text: Option<String>,

    // Cached GPU textures for Kitty Graphics Protocol keyed by (image_id, generation)
    kitty_cache: HashMap<(u32, u64), Arc<RenderImage>>,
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
            focused_pane,
            last_sent_size: None,
            was_live: false,
            metrics: CanvasMetrics::default(),
            scroll_accum: 0.0,
            pressed_button: None,
            selection: None,
            selecting: false,
            marked_text: None,
            kitty_cache: HashMap::new(),
        }
    }

    pub fn copy_to_clipboard(&self, cx: &mut Context<Self>) {
        let frame = self.state.snapshot_frame();
        let text = if let Some((a, b)) = self.selection {
            frame.range_text(a, b)
        } else {
            frame.plain_text()
        };
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
    }

    pub fn paste_from_clipboard(&mut self, cx: &mut Context<Self>) {
        if let Some(item) = cx.read_from_clipboard() {
            if let Some(text) = item.text() {
                self.state.scroll_bottom();
                self.selection = None;
                self.backend.send(HostCommand::PasteBlock {
                    host_id: self.host_id.clone(),
                    session_id: self.session_id.clone(),
                    block_id: self.block_id.clone(),
                    text,
                });
            }
        }
    }

    pub fn sync_appearance(&mut self, font_size: f32, font_family: &str, theme: Theme, focused_pane: bool) {
        let font_changed =
            (self.font_size - font_size).abs() > 0.01 || self.font_family.as_ref() != font_family;
        if font_changed || (focused_pane && !self.focused_pane) {
            self.last_sent_size = None;
        }
        self.font_size = font_size;
        self.font_family = SharedString::from(font_family.to_string());
        self.theme = theme;
        self.focused_pane = focused_pane;
    }

    fn send_bytes(&self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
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
        let sw = (self.metrics.fit_cols as f32 * self.metrics.cell_w).round().max(1.0) as u32;
        let sh = (self.metrics.fit_rows as f32 * self.metrics.cell_h).round().max(1.0) as u32;
        let cw = self.metrics.cell_w.round().max(1.0) as u32;
        let ch = self.metrics.cell_h.round().max(1.0) as u32;
        if let Some(bytes) = self.state.encode_mouse(
            action,
            button,
            Self::mods_bits(mods),
            any_pressed,
            x_px,
            y_px,
            sw,
            sh,
            cw,
            ch,
        ) {
            self.send_bytes(&bytes);
        }
    }

    fn handle_mouse_down(&mut self, button: MouseButton, ev: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus_handle, cx);
        self.backend.mark_seen(&self.host_id, &self.block_id);
        self.backend.send(HostCommand::OwnBlock {
            host_id: self.host_id.clone(),
            session_id: self.session_id.clone(),
            block_id: self.block_id.clone(),
        });
        self.pressed_button = Some(button);

        if self.state.mouse_tracking() && !ev.modifiers.shift {
            self.selection = None;
            self.selecting = false;
            self.send_mouse_to_terminal(0, Self::ghostty_button(button), &ev.modifiers, true, ev.position);
        } else if button == MouseButton::Left {
            let (_, _, col, row) = self.metrics.hit_test(ev.position);
            let abs_row = row.saturating_add(self.metrics.row_start);
            self.selection = Some(((col, abs_row), (col, abs_row)));
            self.selecting = true;
            cx.notify();
        }
    }

    fn handle_mouse_up(&mut self, button: MouseButton, ev: &MouseUpEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let was_pressed = self.pressed_button.take();
        if self.state.mouse_tracking() && !ev.modifiers.shift {
            self.send_mouse_to_terminal(1, Self::ghostty_button(button), &ev.modifiers, false, ev.position);
        } else if self.selecting && was_pressed == Some(MouseButton::Left) {
            self.selecting = false;
            // Clear single-cell non-drag click selection
            if let Some((a, b)) = self.selection {
                if a == b {
                    self.selection = None;
                }
            }
            cx.notify();
        }
    }

    fn handle_mouse_move(&mut self, ev: &MouseMoveEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let any_pressed = ev.pressed_button.is_some() || self.pressed_button.is_some();
        if self.state.mouse_tracking() && !ev.modifiers.shift {
            let btn = ev
                .pressed_button
                .or(self.pressed_button)
                .map(Self::ghostty_button)
                .unwrap_or(0);
            self.send_mouse_to_terminal(2, btn, &ev.modifiers, any_pressed, ev.position);
        } else if self.selecting && ev.pressed_button == Some(MouseButton::Left) {
            let (_, _, col, row) = self.metrics.hit_test(ev.position);
            let abs_row = row.saturating_add(self.metrics.row_start);
            if let Some((anchor, _)) = self.selection {
                self.selection = Some((anchor, (col, abs_row)));
                cx.notify();
            }
        }
    }

    fn handle_key_down(&mut self, event: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let ks = &event.keystroke;
        let platform_mod = if cfg!(target_os = "macos") {
            ks.modifiers.platform
        } else {
            ks.modifiers.control && ks.modifiers.shift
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
        self.selection = None;

        let (gkey, unshifted) = map_gpui_key(&ks.key);
        let mods = Self::mods_bits(&ks.modifiers);

        let utf8_str = ks.key_char.as_deref().unwrap_or("");
        let consumed = if ks.modifiers.shift && !utf8_str.is_empty() && !ks.modifiers.control && !ks.modifiers.alt {
            1 << 0
        } else {
            0
        };

        if gkey != 0 {
            if let Some(encoded) = self.state.encode_key(gkey, mods, consumed, utf8_str, unshifted) {
                self.send_bytes(&encoded);
                cx.stop_propagation();
                return;
            }
        }

        if !utf8_str.is_empty() && !ks.modifiers.control && !ks.modifiers.alt {
            self.send_bytes(utf8_str.as_bytes());
            cx.stop_propagation();
        }
    }

    fn handle_scroll(&mut self, event: &ScrollEvent, _window: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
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

        if self.state.mouse_tracking() || self.state.is_alt_screen() {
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
            self.state.scroll_delta(whole);
            cx.notify();
        }
    }

    fn sync_size_with_rex(&mut self, cols: u16, rows: u16, cell_w: u32, cell_h: u32, is_live: bool) {
        if cols < 4 || rows < 2 {
            return;
        }
        if is_live && !self.was_live {
            self.last_sent_size = None;
        }
        self.was_live = is_live;
        if !is_live {
            return;
        }
        if self.last_sent_size == Some((cols, rows)) {
            return;
        }
        self.last_sent_size = Some((cols, rows));
        self.backend.send(HostCommand::OwnBlock {
            host_id: self.host_id.clone(),
            session_id: self.session_id.clone(),
            block_id: self.block_id.clone(),
        });
        self.backend.send(HostCommand::ResizeBlock {
            host_id: self.host_id.clone(),
            session_id: self.session_id.clone(),
            block_id: self.block_id.clone(),
            cols,
            rows,
            cell_w,
            cell_h,
        });
    }

    /// Resolve (or upload & cache) a GPUI `RenderImage` for each visible Kitty Graphics placement.
    fn resolve_kitty_images(&mut self, placements: &[RettyImagePlacement]) -> Vec<(RettyImagePlacement, Arc<RenderImage>)> {
        if placements.is_empty() {
            return Vec::new();
        }
        let mut out = Vec::with_capacity(placements.len());
        for &p in placements {
            let key = (p.image_id, p.generation);
            let img = if let Some(cached) = self.kitty_cache.get(&key) {
                cached.clone()
            } else if let Some((w, h, mut rgba_bytes)) = self.state.copy_kitty_rgba(p.image_id) {
                // GPUI RenderImage expects premultiplied BGRA8 bytes
                for px in rgba_bytes.chunks_exact_mut(4) {
                    px.swap(0, 2);
                }
                if let Some(buf) = image::RgbaImage::from_raw(w, h, rgba_bytes) {
                    let frame = image::Frame::new(buf);
                    let ri = Arc::new(RenderImage::new(SmallVec::from_elem(frame, 1)));
                    // Keep cache bounded
                    if self.kitty_cache.len() > 64 {
                        self.kitty_cache.clear();
                    }
                    self.kitty_cache.insert(key, ri.clone());
                    ri
                } else {
                    continue;
                }
            } else {
                continue;
            };
            out.push((p, img));
        }
        out
    }
}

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
            self.state.scroll_bottom();
            self.selection = None;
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
        Some(bounds(point(px(cx_px), px(cy_px)), size(px(cw), px(ch))))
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
        let kitty_draw = self.resolve_kitty_images(&frame.images);
        let status = self.state.status();
        let is_live = status == StreamStatus::Live;
        let font_size = px(self.font_size);
        let theme = self.theme;
        let is_focused = window.is_window_active() && (self.focus_handle.is_focused(window) || self.focused_pane);
        let scrolled_back = !frame.viewport_active && frame.scrollback_rows > 0;
        let selection = self.selection;
        let marked_text = self.marked_text.clone();
        let focus_handle_for_ime = self.focus_handle.clone();
        let entity = cx.entity().clone();
        let entity_for_paint = entity.clone();

        let cjk_fallbacks = if cfg!(target_os = "macos") {
            FontFallbacks::from_fonts(vec![
                "PingFang SC".into(),
                "Hiragino Sans GB".into(),
                "Apple Color Emoji".into(),
            ])
        } else if cfg!(target_os = "windows") {
            FontFallbacks::from_fonts(vec![
                "Microsoft YaHei UI".into(),
                "SimSun".into(),
                "Segoe UI Emoji".into(),
            ])
        } else {
            FontFallbacks::from_fonts(vec!["Noto Sans CJK SC".into(), "Noto Color Emoji".into()])
        };

        let base_font = Font {
            family: self.font_family.clone(),
            features: gpui::FontFeatures::default(),
            fallbacks: Some(cjk_fallbacks),
            weight: FontWeight::NORMAL,
            style: FontStyle::Normal,
        };

        div()
            .id(SharedString::from(format!("term-{}-{}", self.host_id, self.block_id)))
            .relative()
            .size_full()
            .bg(rgb(theme.term_bg))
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
            .child(
                canvas(
                    move |canvas_bounds: Bounds<Pixels>, window: &mut Window, cx: &mut gpui::App| {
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
                        let cell_w = (f32::from(sample.width) / 16.0).max(6.0);
                        let cell_h = (f32::from(font_size) * 1.40).ceil().max(12.0);
                        let pad_x = 12.0f32;
                        let pad_y = 4.0f32;
                        let avail_w = (f32::from(canvas_bounds.size.width) - pad_x * 2.0).max(cell_w);
                        let avail_h = (f32::from(canvas_bounds.size.height) - pad_y * 2.0).max(cell_h);
                        let fit_cols = (avail_w / cell_w).floor().clamp(4.0, 400.0) as u16;
                        let fit_rows = (avail_h / cell_h).floor().clamp(2.0, 200.0) as u16;
                        let row_start = if frame.viewport_active && frame.rows > fit_rows && frame.cursor_y >= fit_rows {
                            (frame.cursor_y + 1).saturating_sub(fit_rows)
                        } else {
                            0
                        };

                        let m = CanvasMetrics {
                            origin_x: f32::from(canvas_bounds.origin.x),
                            origin_y: f32::from(canvas_bounds.origin.y),
                            cell_w,
                            cell_h,
                            pad_x,
                            pad_y,
                            fit_cols,
                            fit_rows,
                            row_start,
                        };
                        entity.update(cx, |view, _| {
                            view.metrics = m;
                            view.sync_size_with_rex(
                                fit_cols,
                                fit_rows,
                                cell_w.round() as u32,
                                cell_h.round() as u32,
                                is_live,
                            );
                        });
                        (m, base_font.clone())
                    },
                    move |canvas_bounds, (m, base_font), window, cx| {
                        window.handle_input(
                            &focus_handle_for_ime,
                            ElementInputHandler::new(canvas_bounds, entity_for_paint.clone()),
                            cx,
                        );
                        window.with_content_mask(Some(ContentMask { bounds: canvas_bounds }), |window| {
                            let ox = m.origin_x + m.pad_x;
                            let oy = m.origin_y + m.pad_y;
                            let cell_w = m.cell_w;
                            let cell_h = m.cell_h;
                            let default_fg = rgb(frame.default_fg);
                            let default_bg = rgb(frame.default_bg);
                            let visible_cols = frame.cols.min(m.fit_cols);
                            let row_start = m.row_start;

                            // 0. Kitty Graphics BELOW_BACKGROUND (layer 0)
                            paint_kitty_layer(&kitty_draw, 0, ox, oy, cell_w, cell_h, row_start, window);

                            // 1. Per-cell custom / inverse backgrounds (run-merged)
                            for row in row_start..frame.rows {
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
                            paint_kitty_layer(&kitty_draw, 1, ox, oy, cell_w, cell_h, row_start, window);

                            // 1c. Drag text selection highlight
                            if let Some((a, b)) = selection {
                                if a != b {
                                    let ((sc, sr), (ec, er)) = if (a.1, a.0) <= (b.1, b.0) { (a, b) } else { (b, a) };
                                    let sel_color: Hsla = rgba((theme.accent << 8) | 0x44).into();
                                    for row in sr.max(row_start)..=er.min(frame.rows.saturating_sub(1)) {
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

                            // 2. Text runs per row (narrow runs + wide CJK/emoji anchored at exact columns)
                            let mut seg_text = String::with_capacity(visible_cols as usize + 16);
                            let mut seg_runs: Vec<TextRun> = Vec::with_capacity(16);

                            for row in row_start..frame.rows {
                                let y = oy + (row - row_start) as f32 * cell_h;
                                let mut col = 0u16;
                                while col < visible_cols {
                                    let Some(cell) = frame.cell(col, row) else { break };
                                    if (cell.flags & RETTY_FLAG_SPACER_TAIL) != 0 {
                                        col += 1;
                                        continue;
                                    }
                                    if (cell.flags & RETTY_FLAG_WIDE) != 0 {
                                        let invisible = (cell.flags & RETTY_FLAG_INVISIBLE) != 0;
                                        let s = if invisible { "" } else { frame.cell_str(cell) };
                                        if !s.is_empty() {
                                            let run = make_text_run(cell, s.len(), &base_font, default_fg, default_bg);
                                            let shaped = window.text_system().shape_line(
                                                SharedString::from(s.to_string()),
                                                font_size,
                                                &[run],
                                                None,
                                            );
                                            let _ = shaped.paint(
                                                point(px(ox + col as f32 * cell_w), px(y)),
                                                px(cell_h),
                                                TextAlign::Left,
                                                None,
                                                window,
                                                cx,
                                            );
                                        }
                                        col += 2;
                                        continue;
                                    }

                                    let start_col = col;
                                    seg_text.clear();
                                    seg_runs.clear();
                                    let mut has_visible = false;

                                    while col < visible_cols {
                                        let Some(c) = frame.cell(col, row) else { break };
                                        if (c.flags & (RETTY_FLAG_WIDE | RETTY_FLAG_SPACER_TAIL)) != 0 {
                                            break;
                                        }
                                        let invisible = (c.flags & RETTY_FLAG_INVISIBLE) != 0;
                                        let s = if invisible { "" } else { frame.cell_str(c) };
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
                                        let _ = shaped.paint(
                                            point(px(ox + start_col as f32 * cell_w), px(y)),
                                            px(cell_h),
                                            TextAlign::Left,
                                            None,
                                            window,
                                            cx,
                                        );
                                    }
                                }
                            }

                            // 2b. Kitty Graphics ABOVE_TEXT (layer 2)
                            paint_kitty_layer(&kitty_draw, 2, ox, oy, cell_w, cell_h, row_start, window);

                            // 3. Cursor + live IME preedit overlay
                            if frame.cursor_visible
                                && frame.cursor_x < visible_cols
                                && frame.cursor_y >= row_start
                                && frame.cursor_y < frame.rows
                            {
                                let cx_px = ox + frame.cursor_x as f32 * cell_w;
                                let cy_px = oy + (frame.cursor_y - row_start) as f32 * cell_h;
                                let block_rect = bounds(point(px(cx_px), px(cy_px)), size(px(cell_w), px(cell_h)));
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
                                        2 => bounds(point(px(cx_px), px(cy_px + cell_h - 2.0)), size(px(cell_w), px(2.0))),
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
                    StreamStatus::Connecting => "Connecting…".to_string(),
                    StreamStatus::Reconnecting(d) => format!("Reconnecting ({d})…"),
                    StreamStatus::Ended => "Pane closed".to_string(),
                    StreamStatus::Failed(d) => format!("Stream failed: {d}"),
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
            .when(scrolled_back, |el| {
                el.child(
                    div()
                        .id("jump-bottom")
                        .absolute()
                        .bottom(px(12.0))
                        .right(px(14.0))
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
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.state.scroll_bottom();
                            cx.notify();
                        }))
                        .child("↓ Bottom"),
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
    row_start: u16,
    window: &mut Window,
) {
    for (p, img) in items {
        if p.layer != layer {
            continue;
        }
        let x = ox + p.viewport_col as f32 * cell_w + p.cell_offset_x as f32;
        let y = oy + (p.viewport_row - row_start as i32) as f32 * cell_h + p.cell_offset_y as f32;
        let dest = bounds(
            point(px(x), px(y)),
            size(px(p.pixel_width as f32), px(p.pixel_height as f32)),
        );
        // Compute full image bounds aligned to source crop if a sub-rect is requested
        let img_sz = img.size(0);
        let full_w = img_sz.width.0.max(1) as f32;
        let full_h = img_sz.height.0.max(1) as f32;
        let image_bounds = if p.src_w > 0 && p.src_h > 0 && (p.src_x > 0 || p.src_y > 0 || p.src_w as f32 != full_w || p.src_h as f32 != full_h) {
            let sx = p.pixel_width as f32 / p.src_w as f32;
            let sy = p.pixel_height as f32 / p.src_h as f32;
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
