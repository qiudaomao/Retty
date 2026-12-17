#![allow(dead_code)]
pub mod ffi;

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::Arc;

pub use ffi::{
    RETTY_FLAG_BG_CUSTOM, RETTY_FLAG_BOLD, RETTY_FLAG_DIM, RETTY_FLAG_FG_CUSTOM,
    RETTY_FLAG_INVERSE, RETTY_FLAG_INVISIBLE, RETTY_FLAG_ITALIC, RETTY_FLAG_SPACER_TAIL,
    RETTY_FLAG_STRIKETHROUGH, RETTY_FLAG_UNDERLINE, RettyCell, RettyImagePlacement,
    RettySearchMatch,
};

pub const DEFAULT_SCROLLBACK: u32 = 10_000;

extern "C" fn decode_png_callback(
    png_data: *const u8,
    png_len: usize,
    out_w: *mut u32,
    out_h: *mut u32,
    out_rgba: *mut *mut u8,
    out_rgba_len: *mut usize,
) -> bool {
    if png_data.is_null() || png_len == 0 {
        return false;
    }
    let slice = unsafe { std::slice::from_raw_parts(png_data, png_len) };
    let Ok(img) = image::load_from_memory_with_format(slice, image::ImageFormat::Png) else {
        return false;
    };
    let rgba = img.to_rgba8();
    let (w, h) = rgba.dimensions();
    let mut boxed = rgba.into_raw().into_boxed_slice();
    let len = boxed.len();
    let ptr = boxed.as_mut_ptr();
    std::mem::forget(boxed);
    unsafe {
        *out_w = w;
        *out_h = h;
        *out_rgba = ptr;
        *out_rgba_len = len;
    }
    true
}

extern "C" fn free_png_callback(ptr: *mut u8, len: usize) {
    if !ptr.is_null() && len > 0 {
        unsafe {
            let _ = Box::from_raw(std::ptr::slice_from_raw_parts_mut(ptr, len));
        }
    }
}

/// Register the process-global PNG decoder with libghostty-vt so Kitty Graphics PNGs (`f=100`) decode natively.
pub fn init_kitty_graphics() {
    unsafe {
        ffi::retty_sys_set_png_decoder(decode_png_callback, free_png_callback);
    }
}

pub fn ghostty_key_from_name(name: &str) -> u32 {
    let lower = name.to_ascii_lowercase();
    unsafe { ffi::retty_key_from_name(lower.as_ptr(), lower.len()) }
}

/// Immutable pre-snapshotted BGRA8 pixel buffer for one Kitty Graphics `(image_id, generation)`.
#[derive(Clone, Debug)]
pub struct KittyBgraImage {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

/// Owned snapshot of a rendered terminal frame, including visible Kitty Graphics placements.
#[derive(Clone, Debug)]
pub struct RenderedFrame {
    pub cols: u16,
    pub rows: u16,
    pub cursor_x: u16,
    pub cursor_y: u16,
    pub cursor_visible: bool,
    pub cursor_style: u8,
    pub viewport_active: bool,
    pub scrollback_rows: u32,
    pub viewport_offset: u32,
    pub cell_width_px: u32,
    pub cell_height_px: u32,
    pub is_alt_screen: bool,
    pub mouse_tracking: bool,
    pub default_fg: u32,
    pub default_bg: u32,
    pub cursor_rgb: u32,
    pub cells: Vec<RettyCell>,
    pub utf8: Vec<u8>,
    pub images: Vec<RettyImagePlacement>,
    /// Pre-snapshotted BGRA8 image pixels keyed by `(image_id, generation)` so UI painting never
    /// races with `libghostty-vt` deleting/replacing `image_id` during the next animation frame.
    pub kitty_images: HashMap<(u32, u64), Arc<KittyBgraImage>>,
    pub search_total: u32,
    pub search_selected: Option<u32>,
    pub search_matches: Vec<RettySearchMatch>,
    /// Active pinned scrollback selection projected onto the current viewport `((sc, sr), (ec, er))`.
    pub selection: Option<((u16, u16), (u16, u16))>,
}

impl Default for RenderedFrame {
    fn default() -> Self {
        Self {
            cols: 80,
            rows: 24,
            cursor_x: 0,
            cursor_y: 0,
            cursor_visible: false,
            cursor_style: 1,
            viewport_active: true,
            scrollback_rows: 0,
            viewport_offset: 0,
            cell_width_px: 8,
            cell_height_px: 16,
            is_alt_screen: false,
            mouse_tracking: false,
            default_fg: 0xE6E8EC,
            default_bg: 0x17181B,
            cursor_rgb: 0x5B9BF8,
            cells: Vec::new(),
            utf8: Vec::new(),
            images: Vec::new(),
            kitty_images: HashMap::new(),
            search_total: 0,
            search_selected: None,
            search_matches: Vec::new(),
            selection: None,
        }
    }
}

impl RenderedFrame {
    #[inline]
    pub fn cell(&self, col: u16, row: u16) -> Option<&RettyCell> {
        let idx = row as usize * self.cols as usize + col as usize;
        self.cells.get(idx)
    }

    #[inline]
    pub fn cell_str(&self, cell: &RettyCell) -> &str {
        if cell.utf8_len == 0 {
            return "";
        }
        let start = cell.utf8_offset as usize;
        let end = start + cell.utf8_len as usize;
        self.utf8
            .get(start..end)
            .and_then(|b| std::str::from_utf8(b).ok())
            .unwrap_or("")
    }

    pub fn plain_text(&self) -> String {
        self.range_text((0, 0), (self.cols.saturating_sub(1), self.rows.saturating_sub(1)))
    }

    /// Extract text in inclusive `(col, row)` selection range.
    pub fn range_text(&self, a: (u16, u16), b: (u16, u16)) -> String {
        let ((sc, sr), (ec, er)) = if (a.1, a.0) <= (b.1, b.0) { (a, b) } else { (b, a) };
        let mut out = String::new();
        for row in sr..=er.min(self.rows.saturating_sub(1)) {
            let c0 = if row == sr { sc } else { 0 };
            let c1 = if row == er { ec.min(self.cols.saturating_sub(1)) } else { self.cols.saturating_sub(1) };
            let mut line = String::new();
            for col in c0..=c1 {
                if let Some(c) = self.cell(col, row) {
                    if (c.flags & RETTY_FLAG_SPACER_TAIL) != 0 {
                        continue;
                    }
                    let s = self.cell_str(c);
                    if s.is_empty() {
                        line.push(' ');
                    } else {
                        line.push_str(s);
                    }
                }
            }
            out.push_str(line.trim_end());
            if row < er {
                out.push('\n');
            }
        }
        out
    }
}

pub struct VtTerminal {
    ptr: *mut c_void,
}

unsafe impl Send for VtTerminal {}

impl VtTerminal {
    pub fn new(cols: u16, rows: u16) -> Option<Self> {
        let ptr = unsafe { ffi::retty_term_new(cols.max(2), rows.max(1), DEFAULT_SCROLLBACK) };
        if ptr.is_null() {
            None
        } else {
            Some(Self { ptr })
        }
    }

    pub fn from_snapshot(bytes: &[u8]) -> Option<Self> {
        let ptr = unsafe { ffi::retty_term_from_snapshot(bytes.as_ptr(), bytes.len(), DEFAULT_SCROLLBACK) };
        if ptr.is_null() {
            None
        } else {
            Some(Self { ptr })
        }
    }

    pub fn write(&mut self, bytes: &[u8]) {
        if !bytes.is_empty() {
            unsafe { ffi::retty_term_write(self.ptr, bytes.as_ptr(), bytes.len()) };
        }
    }

    pub fn resize(&mut self, cols: u16, rows: u16, cell_w_px: u32, cell_h_px: u32) {
        if cols > 0 && rows > 0 {
            unsafe { ffi::retty_term_resize(self.ptr, cols, rows, cell_w_px, cell_h_px) };
        }
    }

    /// Cell pixel dimensions (`cell_w_px`, `cell_h_px`) currently configured in `libghostty-vt`.
    /// Returns `(0, 0)` for a decoded snapshot that did not carry pixel dimensions.
    pub fn cell_pixel_size(&self) -> (u32, u32) {
        let mut w = 0u32;
        let mut h = 0u32;
        unsafe { ffi::retty_term_cell_pixel_size(self.ptr, &mut w, &mut h) };
        (w, h)
    }

    pub fn scroll_delta(&mut self, delta_lines: i32) {
        unsafe { ffi::retty_term_scroll_delta(self.ptr, delta_lines) };
    }

    pub fn scroll_bottom(&mut self) {
        unsafe { ffi::retty_term_scroll_bottom(self.ptr) };
    }

    pub fn scroll_to_offset(&mut self, top_row: u32) {
        unsafe { ffi::retty_term_scroll_to_offset(self.ptr, top_row) };
    }

    /// Query the OSC 8 hyperlink URI and inclusive `[start_col, end_col]` span at viewport `(col, row)`.
    pub fn hyperlink_at(&self, col: u16, row: u16) -> Option<(u16, u16, String)> {
        let mut buf = [0u8; 2048];
        let mut sc = col;
        let mut ec = col;
        let n = unsafe {
            ffi::retty_term_hyperlink_at(
                self.ptr,
                col,
                row,
                buf.as_mut_ptr(),
                buf.len(),
                &mut sc,
                &mut ec,
            )
        };
        if n == 0 {
            return None;
        }
        let uri = String::from_utf8_lossy(&buf[..n]).trim().to_string();
        if uri.is_empty() {
            None
        } else {
            Some((sc, ec, uri))
        }
    }

    pub fn is_render_held(&self) -> bool {
        unsafe { ffi::retty_term_is_render_held(self.ptr) }
    }

    pub fn is_kitty_transfer_active(&self) -> bool {
        unsafe { ffi::retty_term_is_kitty_transfer_active(self.ptr) }
    }

    /// Take the latest pending clipboard write emitted via OSC 52 / OSC 1337 / OSC 5522.
    pub fn take_clipboard_write(&mut self) -> Option<String> {
        let mut ptr: *const u8 = std::ptr::null();
        let mut len: usize = 0;
        let ok = unsafe { ffi::retty_term_take_clipboard_write(self.ptr, &mut ptr, &mut len) };
        if !ok || ptr.is_null() || len == 0 {
            return None;
        }
        let bytes = unsafe { std::slice::from_raw_parts(ptr, len) };
        let text = String::from_utf8_lossy(bytes).into_owned();
        if text.is_empty() { None } else { Some(text) }
    }

    pub fn render_hold_gen(&self) -> u64 {
        unsafe { ffi::retty_term_render_hold_gen(self.ptr) }
    }

    pub fn release_render_hold(&mut self) {
        unsafe { ffi::retty_term_release_render_hold(self.ptr) };
    }

    pub fn select_word_viewport(&self, col: u16, row: u16) -> Option<((u16, u16), (u16, u16))> {
        let (mut sc, mut sr, mut ec, mut er) = (0u16, 0u16, 0u16, 0u16);
        let ok = unsafe {
            ffi::retty_term_select_word_viewport(
                self.ptr, col, row, &mut sc, &mut sr, &mut ec, &mut er,
            )
        };
        ok.then_some(((sc, sr), (ec, er)))
    }

    pub fn select_line_viewport(&self, col: u16, row: u16) -> Option<((u16, u16), (u16, u16))> {
        let (mut sc, mut sr, mut ec, mut er) = (0u16, 0u16, 0u16, 0u16);
        let ok = unsafe {
            ffi::retty_term_select_line_viewport(
                self.ptr, col, row, &mut sc, &mut sr, &mut ec, &mut er,
            )
        };
        ok.then_some(((sc, sr), (ec, er)))
    }

    pub fn selection_begin(&mut self, col: u16, row: u16, granularity: u8) -> bool {
        unsafe { ffi::retty_term_selection_begin(self.ptr, col, row, granularity) }
    }

    pub fn selection_update(&mut self, col: u16, row: u16) -> bool {
        unsafe { ffi::retty_term_selection_update(self.ptr, col, row) }
    }

    pub fn selection_clear(&mut self) {
        unsafe { ffi::retty_term_selection_clear(self.ptr) };
    }

    pub fn selection_viewport_range(&self) -> Option<((u16, u16), (u16, u16))> {
        let (mut sc, mut sr, mut ec, mut er) = (0u16, 0u16, 0u16, 0u16);
        let ok = unsafe {
            ffi::retty_term_selection_viewport_range(
                self.ptr, &mut sc, &mut sr, &mut ec, &mut er,
            )
        };
        ok.then_some(((sc, sr), (ec, er)))
    }

    pub fn selection_text(&mut self) -> Option<String> {
        let mut ptr: *const u8 = std::ptr::null();
        let mut len: usize = 0;
        let ok = unsafe { ffi::retty_term_selection_text(self.ptr, &mut ptr, &mut len) };
        if !ok || ptr.is_null() || len == 0 {
            return None;
        }
        let bytes = unsafe { std::slice::from_raw_parts(ptr, len) };
        Some(String::from_utf8_lossy(bytes).into_owned())
    }

    pub fn search_set(&mut self, query: &str) {
        let bytes = query.as_bytes();
        unsafe { ffi::retty_term_search_set(self.ptr, bytes.as_ptr(), bytes.len()) };
    }

    pub fn search_step(&mut self, next: bool) -> bool {
        unsafe { ffi::retty_term_search_step(self.ptr, next) }
    }

    pub fn search_snapshot(&mut self) -> (u32, Option<u32>, Vec<RettySearchMatch>) {
        let mut raw = ffi::RettySearchState::default();
        let active = unsafe { ffi::retty_term_search_state(self.ptr, &mut raw) };
        if !active {
            return (0, None, Vec::new());
        }
        let matches = if raw.matches.is_null() || raw.match_count == 0 {
            Vec::new()
        } else {
            unsafe { std::slice::from_raw_parts(raw.matches, raw.match_count) }.to_vec()
        };
        let sel = (raw.selected_index >= 0).then_some(raw.selected_index as u32);
        (raw.total_matches, sel, matches)
    }

    pub fn set_default_colors(&mut self, fg_rgb: u32, bg_rgb: u32, cursor_rgb: u32) {
        unsafe { ffi::retty_term_set_default_colors(self.ptr, fg_rgb, bg_rgb, cursor_rgb) };
    }

    pub fn is_alt_screen(&self) -> bool {
        unsafe { ffi::retty_term_is_alt_screen(self.ptr) }
    }

    pub fn mouse_tracking(&self) -> bool {
        unsafe { ffi::retty_term_mouse_tracking(self.ptr) }
    }

    pub fn bracketed_paste(&self) -> bool {
        unsafe { ffi::retty_term_bracketed_paste(self.ptr) }
    }

    pub fn pwd(&self) -> Option<String> {
        let mut buf = [0u8; 2048];
        let n = unsafe { ffi::retty_term_pwd(self.ptr, buf.as_mut_ptr(), buf.len()) };
        if n == 0 {
            return None;
        }
        let s = String::from_utf8_lossy(&buf[..n]).trim().to_string();
        if s.is_empty() { None } else { Some(s) }
    }

    pub fn size(&self) -> (u16, u16) {
        let mut cols = 0u16;
        let mut rows = 0u16;
        unsafe { ffi::retty_term_size(self.ptr, &mut cols, &mut rows) };
        (cols, rows)
    }

    pub fn copy_kitty_rgba(&self, image_id: u32) -> Option<(u32, u32, Vec<u8>)> {
        let mut w = 0u32;
        let mut h = 0u32;
        let mut ptr: *mut u8 = std::ptr::null_mut();
        let mut len = 0usize;
        let ok = unsafe { ffi::retty_term_copy_kitty_rgba(self.ptr, image_id, &mut w, &mut h, &mut ptr, &mut len) };
        if !ok || ptr.is_null() || len == 0 {
            return None;
        }
        let bytes = unsafe { std::slice::from_raw_parts(ptr, len) }.to_vec();
        unsafe { ffi::retty_free_bytes(ptr) };
        Some((w, h, bytes))
    }

    /// Copy a Kitty image's pixels directly into a newly allocated BGRA8 buffer in a single pass
    /// (avoiding an intermediate C malloc/memcpy + separate R/B swap pass for GPUI RenderImage).
    pub fn copy_kitty_bgra(&self, image_id: u32) -> Option<(u32, u32, Vec<u8>)> {
        let mut w = 0u32;
        let mut h = 0u32;
        if !unsafe { ffi::retty_term_kitty_image_dims(self.ptr, image_id, &mut w, &mut h) } {
            return None;
        }
        let byte_len = (w as usize).checked_mul(h as usize)?.checked_mul(4)?;
        if byte_len == 0 {
            return None;
        }
        let mut buf: Vec<u8> = Vec::with_capacity(byte_len);
        let ok = unsafe {
            ffi::retty_term_copy_kitty_bgra_into(self.ptr, image_id, buf.as_mut_ptr(), byte_len)
        };
        if !ok {
            return None;
        }
        unsafe { buf.set_len(byte_len) };
        Some((w, h, buf))
    }

    /// Copy a Kitty image's pixels directly into a newly allocated BGRA8 buffer in a single pass,
    /// consulting the pre-`render_hold` snapshot cache for `(image_id, generation)` first so
    /// frames stay available even while `libghostty-vt` deletes `image_id` mid-replacement.
    pub fn copy_kitty_bgra_for_gen(&self, image_id: u32, generation: u64) -> Option<KittyBgraImage> {
        let mut w = 0u32;
        let mut h = 0u32;
        if !unsafe {
            ffi::retty_term_kitty_image_dims_for_gen(self.ptr, image_id, generation, &mut w, &mut h)
        } {
            return None;
        }
        let byte_len = (w as usize).checked_mul(h as usize)?.checked_mul(4)?;
        if byte_len == 0 {
            return None;
        }
        let mut buf: Vec<u8> = Vec::with_capacity(byte_len);
        let ok = unsafe {
            ffi::retty_term_copy_kitty_bgra_for_gen_into(
                self.ptr,
                image_id,
                generation,
                buf.as_mut_ptr(),
                byte_len,
            )
        };
        if !ok {
            return None;
        }
        unsafe { buf.set_len(byte_len) };
        Some(KittyBgraImage {
            width: w,
            height: h,
            bgra: buf,
        })
    }

    pub fn render(&mut self) -> Option<RenderedFrame> {
        let mut raw = ffi::RettyFrame::default();
        let ok = unsafe { ffi::retty_term_render(self.ptr, &mut raw) };
        if !ok {
            return None;
        }
        let cells = if raw.cells.is_null() || raw.cell_count == 0 {
            Vec::new()
        } else {
            unsafe { std::slice::from_raw_parts(raw.cells, raw.cell_count) }.to_vec()
        };
        let utf8 = if raw.utf8.is_null() || raw.utf8_len == 0 {
            Vec::new()
        } else {
            unsafe { std::slice::from_raw_parts(raw.utf8, raw.utf8_len) }.to_vec()
        };
        let images = if raw.images.is_null() || raw.image_count == 0 {
            Vec::new()
        } else {
            unsafe { std::slice::from_raw_parts(raw.images, raw.image_count) }.to_vec()
        };
        let (search_total, search_selected, search_matches) = self.search_snapshot();
        let selection = self.selection_viewport_range();
        let is_alt_screen = self.is_alt_screen();
        let mouse_tracking = self.mouse_tracking();
        Some(RenderedFrame {
            cols: raw.cols,
            rows: raw.rows,
            cursor_x: raw.cursor_x,
            cursor_y: raw.cursor_y,
            cursor_visible: raw.cursor_visible != 0,
            cursor_style: raw.cursor_style,
            viewport_active: raw.viewport_active != 0,
            scrollback_rows: raw.scrollback_rows,
            viewport_offset: raw.viewport_offset,
            cell_width_px: raw.cell_width_px,
            cell_height_px: raw.cell_height_px,
            is_alt_screen,
            mouse_tracking,
            default_fg: raw.default_fg_rgb,
            default_bg: raw.default_bg_rgb,
            cursor_rgb: raw.cursor_rgb,
            cells,
            utf8,
            images,
            kitty_images: HashMap::new(),
            search_total,
            search_selected,
            search_matches,
            selection,
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn encode_mouse(
        &mut self,
        action: u8,
        button: u8,
        mods: u16,
        any_button_pressed: bool,
        x_px: f32,
        y_px: f32,
        screen_w_px: u32,
        screen_h_px: u32,
        cell_w_px: u32,
        cell_h_px: u32,
    ) -> Option<Vec<u8>> {
        let mut out = [0u8; 64];
        let n = unsafe {
            ffi::retty_term_encode_mouse(
                self.ptr,
                action,
                button,
                mods,
                any_button_pressed,
                x_px,
                y_px,
                screen_w_px,
                screen_h_px,
                cell_w_px,
                cell_h_px,
                out.as_mut_ptr(),
                out.len(),
            )
        };
        if n == 0 {
            None
        } else {
            Some(out[..n].to_vec())
        }
    }

    pub fn encode_key(
        &mut self,
        ghostty_key: u32,
        mods: u16,
        consumed_mods: u16,
        utf8: &str,
        unshifted_cp: u32,
    ) -> Option<Vec<u8>> {
        let mut out = [0u8; 128];
        let bytes = utf8.as_bytes();
        let n = unsafe {
            ffi::retty_term_encode_key(
                self.ptr,
                ghostty_key,
                mods,
                consumed_mods,
                bytes.as_ptr(),
                bytes.len(),
                unshifted_cp,
                out.as_mut_ptr(),
                out.len(),
            )
        };
        if n == 0 {
            None
        } else {
            Some(out[..n].to_vec())
        }
    }
}

impl Drop for VtTerminal {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            unsafe { ffi::retty_term_free(self.ptr) };
            self.ptr = std::ptr::null_mut();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_vt_output_and_kitty_graphics_via_libghostty() {
        init_kitty_graphics();
        let mut term = VtTerminal::new(40, 10).expect("create libghostty terminal");
        term.write(b"\x1b[32mHello\x1b[0m Retty!\r\n");
        // Send a 2x2 red RGBA Kitty graphics image (f=32, s=2, v=2, a=T, i=42)
        // 16 bytes of [255, 0, 0, 255] * 4, base64-encoded
        let pixels: Vec<u8> = [255u8, 0, 0, 255].repeat(4);
        let b64 = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &pixels);
        let cmd = format!("\x1b_Ga=T,f=32,s=2,v=2,i=42;{b64}\x1b\\");
        term.write(cmd.as_bytes());
        let frame = term.render().expect("render frame");
        assert!(frame.plain_text().contains("Hello Retty!"));
        assert_eq!(frame.images.len(), 1, "expected 1 Kitty graphics placement");
        assert_eq!(frame.images[0].image_id, 42);
        let (w, h, rgba) = term.copy_kitty_rgba(42).expect("fetch kitty rgba pixels");
        assert_eq!((w, h, rgba.len()), (2, 2, 16));
        assert_eq!(&rgba[0..4], &[255, 0, 0, 255]);
    }

    #[test]
    fn tracks_bracketed_paste_osc7_pwd_and_size() {
        let mut term = VtTerminal::new(80, 24).expect("create libghostty terminal");
        assert_eq!(term.size(), (80, 24));
        assert!(!term.bracketed_paste());

        term.write(b"\x1b[?2004h");
        assert!(term.bracketed_paste());
        term.write(b"\x1b[?2004l");
        assert!(!term.bracketed_paste());

        term.write(b"\x1b]7;file://my-mac/Users/zfu/proj/Retty\x07");
        assert_eq!(term.pwd().as_deref(), Some("file://my-mac/Users/zfu/proj/Retty"));

        term.resize(120, 36, 8, 16);
        assert_eq!(term.size(), (120, 36));
    }

    #[test]
    fn encodes_shift_enter_and_shift_tab_in_kitty_and_modify_other_keys_modes() {
        let mut term = VtTerminal::new(80, 24).expect("create libghostty terminal");
        let enter_key = ghostty_key_from_name("enter");
        let tab_key = ghostty_key_from_name("tab");
        assert_ne!(enter_key, 0);
        assert_ne!(tab_key, 0);

        // Enable Kitty keyboard protocol (disambiguate = 1, as used by Claude Code / OpenCode / Codex / Antigravity)
        term.write(b"\x1b[>1u");
        let shift_enter = term
            .encode_key(enter_key, 1 << 0, 0, "", 13)
            .expect("encode shift+enter");
        assert_eq!(shift_enter, b"\x1b[13;2u");

        let shift_tab = term
            .encode_key(tab_key, 1 << 0, 0, "", 9)
            .expect("encode shift+tab");
        assert_eq!(shift_tab, b"\x1b[9;2u");

        // Pop Kitty mode and enable xterm modifyOtherKeys=2
        term.write(b"\x1b[<u\x1b[>4;2m");
        let mok_shift_enter = term
            .encode_key(enter_key, 1 << 0, 0, "", 13)
            .expect("encode modifyOtherKeys shift+enter");
        assert_eq!(mok_shift_enter, b"\x1b[27;2;13~");
    }

    #[test]
    fn marks_wide_cjk_cell_under_cursor_for_double_width_cursor() {
        let mut term = VtTerminal::new(40, 10).expect("create libghostty terminal");
        // Write "Rex悬浮" and move cursor back onto '悬' (col 3)
        term.write("Rex悬浮".as_bytes());
        term.write(b"\x1b[1;4H"); // 1-based row 1, col 4 -> 0-based (3, 0)
        let frame = term.render().expect("render frame");
        assert_eq!((frame.cursor_x, frame.cursor_y), (3, 0));
        let cell = frame.cell(frame.cursor_x, frame.cursor_y).expect("cursor cell");
        assert_ne!(
            cell.flags & ffi::RETTY_FLAG_WIDE,
            0,
            "wide CJK character under cursor should carry RETTY_FLAG_WIDE"
        );
        assert_eq!(frame.cell_str(cell), "悬");
    }

    #[test]
    fn clears_scrollback_history_and_screen_with_ed3_ed2() {
        let mut term = VtTerminal::new(40, 5).expect("create libghostty terminal");
        for i in 0..20 {
            term.write(format!("line {i}\r\n").as_bytes());
        }
        let before = term.render().expect("render before clear");
        assert!(before.scrollback_rows > 0, "expected scrollback history before clear");

        term.write(b"\x1b[3J\x1b[2J\x1b[H");
        let after = term.render().expect("render after clear");
        assert_eq!(after.scrollback_rows, 0, "scrollback history should be cleared");
        assert!(after.plain_text().trim().is_empty(), "active screen should be cleared");
    }

    #[test]
    fn synchronized_output_mode_2026_holds_pre_frame_until_release() {
        let mut term = VtTerminal::new(40, 6).expect("create libghostty terminal");
        term.write(b"BEFORE");
        let f0 = term.render().expect("initial frame");
        assert!(f0.plain_text().contains("BEFORE"));
        assert!(!term.is_render_held());

        // Enter DEC Mode 2026 and rewrite the screen: render() must keep the captured pre-hold frame
        term.write(b"\x1b[?2026h\x1b[2J\x1b[HMIDDLE");
        assert!(term.is_render_held());
        assert_eq!(term.render_hold_gen(), 1);
        let held = term.render().expect("held frame");
        assert!(held.plain_text().contains("BEFORE"));
        assert!(!held.plain_text().contains("MIDDLE"));

        // Exit DEC Mode 2026: render() immediately shows the completed update
        term.write(b"AFTER\x1b[?2026l");
        assert!(!term.is_render_held());
        let done = term.render().expect("post-hold frame");
        assert!(done.plain_text().contains("MIDDLEAFTER"));

        // Safety timeout release clears stuck Mode 2026
        term.write(b"\x1b[?2026h\x1b[2J\x1b[HSTUCK");
        assert!(term.is_render_held());
        term.release_render_hold();
        assert!(!term.is_render_held());
        let released = term.render().expect("released frame");
        assert!(released.plain_text().contains("STUCK"));
    }

    #[test]
    fn native_word_line_selection_and_scrollback_search() {
        let mut term = VtTerminal::new(40, 4).expect("create libghostty terminal");
        term.write(b"alpha_one beta-two gamma\r\n");
        for i in 0..8 {
            term.write(format!("filler line {i}\r\n").as_bytes());
        }
        term.write(b"last alpha_one match");

        // Word & line selection on visible bottom row
        let frame = term.render().expect("render");
        let row = (0..frame.rows)
            .find(|&r| frame.range_text((0, r), (39, r)).contains("last alpha_one match"))
            .expect("find bottom row");
        let (ws, we) = term.select_word_viewport(6, row).expect("select word");
        assert_eq!(frame.range_text(ws, we), "alpha_one");

        let (ls, le) = term.select_line_viewport(6, row).expect("select line");
        assert_eq!(frame.range_text(ls, le), "last alpha_one match");

        // Search finds both scrollback and active matches, numbered top-to-bottom (0 = topmost, 1 = bottommost)
        term.search_set("ALPHA_ONE");
        let f1 = term.render().expect("render search 1");
        assert_eq!(f1.search_total, 2);
        assert_eq!(f1.search_selected, Some(0));
        assert!(
            f1.plain_text().contains("alpha_one beta-two"),
            "initial match 1/2 should be the topmost match in scrollback"
        );
        assert!(f1.search_matches.iter().any(|m| m.is_selected != 0));

        // Stepping forward (Enter / down) moves downward to match 2/2 at the bottom
        assert!(term.search_step(true));
        let f2 = term.render().expect("render search 2");
        assert_eq!(f2.search_selected, Some(1));
        assert!(
            f2.plain_text().contains("last alpha_one match"),
            "stepping forward (Enter) should move downward to bottom match"
        );

        // Stepping backward (Shift+Enter / up) moves back upward to match 1/2
        assert!(term.search_step(false));
        let f2_back = term.render().expect("render search back");
        assert_eq!(f2_back.search_selected, Some(0));
        assert!(f2_back.plain_text().contains("alpha_one beta-two"));

        // Clearing search removes matches
        term.search_set("");
        let f3 = term.render().expect("render cleared");
        assert_eq!(f3.search_total, 0);
        assert!(f3.search_matches.is_empty());
    }

    #[test]
    fn scrollback_pinned_selection_tracks_scroll_and_extracts_multi_screen_text() {
        let mut term = VtTerminal::new(40, 4).expect("create libghostty terminal");
        for i in 0..20 {
            term.write(format!("line_{i:02}_payload\r\n").as_bytes());
        }
        term.write(b"line_20_tail");

        // Begin selection at bottom visible row (`line_20_tail`), scroll up 12 lines, extend to top row
        let bottom_frame = term.render().expect("bottom frame");
        let last_row = bottom_frame.rows - 1;
        assert!(term.selection_begin(11, last_row, 0));
        // Bare click without drag should not highlight yet
        assert!(term.render().expect("after bare click").selection.is_none());

        term.scroll_delta(-12);
        assert!(term.selection_update(0, 0));

        // Selection is now spanning multiple screens: viewport projection starts at (0, 0) and clips to bottom
        let scrolled = term.render().expect("scrolled frame");
        assert_eq!(scrolled.selection, Some(((0, 0), (39, last_row))));

        // Extracted full text includes lines across the entire multi-screen range (including off-screen bottom!)
        let text = term.selection_text().expect("multi-screen selection text");
        assert!(text.contains("line_20_tail"), "expected bottom anchor line in {text:?}");
        assert!(text.contains("line_10_payload"), "expected intermediate off-screen line in {text:?}");
        assert!(text.contains("line_05_payload"), "expected top scrolled line in {text:?}");

        // Scrolling up 2 lines shifts the selection top from row 0 -> row 2 (moves with text!)
        term.scroll_delta(-2);
        let shifted = term.render().expect("shifted frame");
        let ((sc, sr), _) = shifted.selection.expect("shifted selection visible");
        assert_eq!((sc, sr), (0, 2));

        // Scrolling up 2 more lines pushes the selection completely below the 4-row viewport
        term.scroll_delta(-2);
        assert!(term.render().expect("offscreen frame").selection.is_none());

        // Clearing selection removes both viewport highlight and extracted text
        term.selection_clear();
        assert!(term.render().expect("cleared").selection.is_none());
        assert!(term.selection_text().is_none());
    }

    #[test]
    fn osc8_hyperlink_and_scroll_to_offset() {
        let mut term = VtTerminal::new(60, 4).expect("create libghostty terminal");
        term.write(b"See \x1b]8;;https://example.com/docs\x1b\\Docs Link\x1b]8;;\x1b\\ now\r\n");
        let (sc, ec, uri) = term.hyperlink_at(6, 0).expect("expected OSC 8 hyperlink");
        assert_eq!(uri, "https://example.com/docs");
        assert_eq!((sc, ec), (4, 12));
        assert!(term.hyperlink_at(0, 0).is_none());

        for i in 0..16 {
            term.write(format!("scroll_line_{i:02}\r\n").as_bytes());
        }
        let bottom = term.render().expect("bottom");
        assert!(bottom.scrollback_rows >= 10);
        assert_eq!(bottom.viewport_offset, bottom.scrollback_rows);

        term.scroll_to_offset(2);
        let top = term.render().expect("scrolled to row 2");
        assert_eq!(top.viewport_offset, 2);
        assert!(!top.viewport_active);

        term.scroll_to_offset(top.scrollback_rows);
        let back = term.render().expect("back to bottom");
        assert!(back.viewport_active);
    }

    #[test]
    fn tracks_kitty_chunked_transfer_and_cell_pixel_size() {
        let mut term = VtTerminal::new(40, 10).expect("create libghostty terminal");
        term.resize(40, 10, 16, 32);
        let f = term.render().expect("frame");
        assert_eq!((f.cell_width_px, f.cell_height_px), (16, 32));
        assert!(!term.is_kitty_transfer_active());

        // Multi-chunk Kitty transmission (m=1) holds active across split writes until m=0 completes
        term.write(b"\x1b_Ga=T,f=32,s=1,v=1,i=7,m=1;AA");
        assert!(term.is_kitty_transfer_active());
        term.write(b"AA\x1b\\");
        assert!(term.is_kitty_transfer_active());
        term.write(b"\x1b_Gm=0;AAAA\x1b\\");
        assert!(!term.is_kitty_transfer_active());
    }

    #[test]
    fn preserves_kitty_pixels_in_render_hold_when_next_frame_replaces_same_id() {
        let mut term = VtTerminal::new(40, 12).expect("create terminal");
        term.resize(40, 12, 16, 32);

        // Frame 1: 2x2 bright red RGBA [255, 0, 0, 255] with i=1, p=1 wrapped in Mode 2026
        let red_b64 = base64::Engine::encode(
            &base64::engine::general_purpose::STANDARD,
            [255u8, 0, 0, 255].repeat(4),
        );
        let f1_seq = format!(
            "\x1b[?2026h\x1b[H\x1b_Gt=d,m=0,a=T,f=32,s=2,v=2,i=1,p=1,C=1,q=2;{red_b64}\x1b\\\x1b[?2026l"
        );
        term.write(f1_seq.as_bytes());
        let f1 = term.render().expect("render f1");
        assert_eq!(f1.images.len(), 1);
        let g1 = f1.images[0].generation;

        // Frame 2 starts immediately with Mode 2026 + m=1 on the SAME i=1:
        // libghostty-vt deletes live storage[1] mid-chunk, but on_render_hold must have
        // snapshotted Frame 1's exact BGRA pixels [B=0, G=0, R=255, A=255]!
        let green_b64 = base64::Engine::encode(
            &base64::engine::general_purpose::STANDARD,
            [0u8, 255, 0, 255].repeat(4),
        );
        let f2_mid = format!(
            "\x1b[?2026h\x1b[H\x1b_Gt=d,m=1,a=T,f=32,s=2,v=2,i=1,p=1,C=1,q=2;{}\x1b\\",
            &green_b64[..8]
        );
        term.write(f2_mid.as_bytes());
        assert!(term.is_render_held());
        assert!(term.is_kitty_transfer_active());

        let held_frame = term.render().expect("render held f1");
        assert_eq!(held_frame.images.len(), 1);
        assert_eq!(held_frame.images[0].generation, g1);
        let px = term
            .copy_kitty_bgra_for_gen(1, g1)
            .expect("snapshotted Frame 1 BGRA pixels must remain available mid-replacement");
        assert_eq!((px.width, px.height), (2, 2));
        assert_eq!(&px.bgra[0..4], &[0, 0, 255, 255]); // Red in BGRA8!
    }

    #[test]
    fn decodes_osc52_clipboard_writes_bel_st_utf8_and_chunked() {
        let mut term = VtTerminal::new(80, 24).expect("create terminal");
        assert_eq!(term.take_clipboard_write(), None);

        // OSC 52 with BEL terminator
        term.write(b"\x1b]52;c;aGVsbG8gd29ybGQ=\x07");
        assert_eq!(term.take_clipboard_write().as_deref(), Some("hello world"));
        assert_eq!(term.take_clipboard_write(), None);

        // OSC 52 with ST terminator and UTF-8 Chinese text ("你好世界")
        let zh_b64 = base64::Engine::encode(
            &base64::engine::general_purpose::STANDARD,
            "你好世界".as_bytes(),
        );
        let st_seq = format!("\x1b]52;c;{zh_b64}\x1b\\");
        term.write(st_seq.as_bytes());
        assert_eq!(term.take_clipboard_write().as_deref(), Some("你好世界"));

        // OSC 52 split across two VT chunks with empty clipboard target (`;`)
        // base64("split test") == "c3BsaXQgdGVzdA=="
        term.write(b"\x1b]52;;c3BsaXQg");
        assert_eq!(term.take_clipboard_write(), None);
        term.write(b"dGVzdA==\x07");
        assert_eq!(term.take_clipboard_write().as_deref(), Some("split test"));

        // OSC 52 read query (`?`) must NOT produce a clipboard write
        term.write(b"\x1b]52;c;?\x07");
        assert_eq!(term.take_clipboard_write(), None);
    }
}
