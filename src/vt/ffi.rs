#![allow(dead_code)]
use std::ffi::c_void;

pub const RETTY_FLAG_BOLD: u16 = 1 << 0;
pub const RETTY_FLAG_ITALIC: u16 = 1 << 1;
pub const RETTY_FLAG_UNDERLINE: u16 = 1 << 2;
pub const RETTY_FLAG_STRIKETHROUGH: u16 = 1 << 3;
pub const RETTY_FLAG_INVERSE: u16 = 1 << 4;
pub const RETTY_FLAG_DIM: u16 = 1 << 5;
pub const RETTY_FLAG_INVISIBLE: u16 = 1 << 6;
pub const RETTY_FLAG_WIDE: u16 = 1 << 7;
pub const RETTY_FLAG_SPACER_TAIL: u16 = 1 << 8;
pub const RETTY_FLAG_FG_CUSTOM: u16 = 1 << 9;
pub const RETTY_FLAG_BG_CUSTOM: u16 = 1 << 10;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct RettyCell {
    pub utf8_offset: u32,
    pub utf8_len: u16,
    pub flags: u16,
    pub fg_rgb: u32,
    pub bg_rgb: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct RettyImagePlacement {
    pub image_id: u32,
    pub generation: u64,
    pub layer: u8,
    pub z: i32,
    pub viewport_col: i32,
    pub viewport_row: i32,
    pub cell_offset_x: u32,
    pub cell_offset_y: u32,
    pub pixel_width: u32,
    pub pixel_height: u32,
    pub src_x: u32,
    pub src_y: u32,
    pub src_w: u32,
    pub src_h: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RettySearchMatch {
    pub start_col: u16,
    pub start_row: u16,
    pub end_col: u16,
    pub end_row: u16,
    pub is_selected: u8,
}

#[repr(C)]
#[derive(Debug)]
pub struct RettySearchState {
    pub total_matches: u32,
    pub selected_index: i32,
    pub matches: *const RettySearchMatch,
    pub match_count: usize,
}

impl Default for RettySearchState {
    fn default() -> Self {
        Self {
            total_matches: 0,
            selected_index: -1,
            matches: std::ptr::null(),
            match_count: 0,
        }
    }
}

#[repr(C)]
#[derive(Debug)]
pub struct RettyFrame {
    pub cols: u16,
    pub rows: u16,
    pub cursor_x: u16,
    pub cursor_y: u16,
    pub cursor_visible: u8,
    pub cursor_style: u8,
    pub cursor_blinking: u8,
    pub viewport_active: u8,
    pub scrollback_rows: u32,
    pub viewport_offset: u32,
    pub cell_width_px: u32,
    pub cell_height_px: u32,
    pub default_fg_rgb: u32,
    pub default_bg_rgb: u32,
    pub cursor_rgb: u32,
    pub cells: *const RettyCell,
    pub cell_count: usize,
    pub utf8: *const u8,
    pub utf8_len: usize,
    pub images: *const RettyImagePlacement,
    pub image_count: usize,
}

impl Default for RettyFrame {
    fn default() -> Self {
        Self {
            cols: 0,
            rows: 0,
            cursor_x: 0,
            cursor_y: 0,
            cursor_visible: 0,
            cursor_style: 1,
            cursor_blinking: 0,
            viewport_active: 1,
            scrollback_rows: 0,
            viewport_offset: 0,
            cell_width_px: 8,
            cell_height_px: 16,
            default_fg_rgb: 0xE6E8EC,
            default_bg_rgb: 0x17181B,
            cursor_rgb: 0x5B9BF8,
            cells: std::ptr::null(),
            cell_count: 0,
            utf8: std::ptr::null(),
            utf8_len: 0,
            images: std::ptr::null(),
            image_count: 0,
        }
    }
}

pub type RettyPngDecodeCb = extern "C" fn(
    png_data: *const u8,
    png_len: usize,
    out_w: *mut u32,
    out_h: *mut u32,
    out_rgba: *mut *mut u8,
    out_rgba_len: *mut usize,
) -> bool;

pub type RettyPngFreeCb = extern "C" fn(ptr: *mut u8, len: usize);

extern "C" {
    pub fn retty_sys_set_png_decoder(decode_cb: RettyPngDecodeCb, free_cb: RettyPngFreeCb);
    pub fn retty_term_new(cols: u16, rows: u16, scrollback_lines: u32) -> *mut c_void;
    pub fn retty_term_free(term: *mut c_void);
    pub fn retty_term_write(term: *mut c_void, data: *const u8, len: usize);
    pub fn retty_term_resize(term: *mut c_void, cols: u16, rows: u16, cell_w_px: u32, cell_h_px: u32);
    pub fn retty_term_cell_pixel_size(term: *mut c_void, out_w: *mut u32, out_h: *mut u32);
    pub fn retty_term_reset(term: *mut c_void);
    pub fn retty_term_scroll_delta(term: *mut c_void, delta_lines: i32);
    pub fn retty_term_scroll_bottom(term: *mut c_void);
    pub fn retty_term_scroll_to_offset(term: *mut c_void, target_top_row: u32);
    pub fn retty_term_hyperlink_at(
        term: *mut c_void,
        col: u16,
        row: u16,
        out_buf: *mut u8,
        out_cap: usize,
        out_start_col: *mut u16,
        out_end_col: *mut u16,
    ) -> usize;
    pub fn retty_term_is_render_held(term: *mut c_void) -> bool;
    pub fn retty_term_is_kitty_transfer_active(term: *mut c_void) -> bool;
    pub fn retty_term_take_clipboard_write(
        term: *mut c_void,
        out_ptr: *mut *const u8,
        out_len: *mut usize,
    ) -> bool;
    pub fn retty_term_render_hold_gen(term: *mut c_void) -> u64;
    pub fn retty_term_release_render_hold(term: *mut c_void);
    pub fn retty_term_select_word_viewport(
        term: *mut c_void,
        col: u16,
        row: u16,
        out_sc: *mut u16,
        out_sr: *mut u16,
        out_ec: *mut u16,
        out_er: *mut u16,
    ) -> bool;
    pub fn retty_term_select_line_viewport(
        term: *mut c_void,
        col: u16,
        row: u16,
        out_sc: *mut u16,
        out_sr: *mut u16,
        out_ec: *mut u16,
        out_er: *mut u16,
    ) -> bool;
    pub fn retty_term_selection_begin(
        term: *mut c_void,
        col: u16,
        row: u16,
        granularity: u8,
    ) -> bool;
    pub fn retty_term_selection_update(term: *mut c_void, col: u16, row: u16) -> bool;
    pub fn retty_term_selection_clear(term: *mut c_void);
    pub fn retty_term_selection_viewport_range(
        term: *mut c_void,
        out_sc: *mut u16,
        out_sr: *mut u16,
        out_ec: *mut u16,
        out_er: *mut u16,
    ) -> bool;
    pub fn retty_term_selection_text(
        term: *mut c_void,
        out_ptr: *mut *const u8,
        out_len: *mut usize,
    ) -> bool;
    pub fn retty_term_search_set(term: *mut c_void, needle: *const u8, len: usize);
    pub fn retty_term_search_step(term: *mut c_void, next: bool) -> bool;
    pub fn retty_term_search_state(term: *mut c_void, out: *mut RettySearchState) -> bool;
    pub fn retty_term_set_default_colors(term: *mut c_void, fg_rgb: u32, bg_rgb: u32, cursor_rgb: u32);
    pub fn retty_term_render(term: *mut c_void, out: *mut RettyFrame) -> bool;
    pub fn retty_term_copy_kitty_rgba(
        term: *mut c_void,
        image_id: u32,
        out_w: *mut u32,
        out_h: *mut u32,
        out_rgba: *mut *mut u8,
        out_len: *mut usize,
    ) -> bool;
    pub fn retty_term_kitty_image_dims(
        term: *mut c_void,
        image_id: u32,
        out_w: *mut u32,
        out_h: *mut u32,
    ) -> bool;
    pub fn retty_term_copy_kitty_bgra_into(
        term: *mut c_void,
        image_id: u32,
        dst: *mut u8,
        dst_len: usize,
    ) -> bool;
    pub fn retty_term_kitty_image_dims_for_gen(
        term: *mut c_void,
        image_id: u32,
        generation: u64,
        out_w: *mut u32,
        out_h: *mut u32,
    ) -> bool;
    pub fn retty_term_copy_kitty_bgra_for_gen_into(
        term: *mut c_void,
        image_id: u32,
        generation: u64,
        dst: *mut u8,
        dst_len: usize,
    ) -> bool;
    pub fn retty_free_bytes(ptr: *mut u8);
    pub fn retty_term_is_alt_screen(term: *mut c_void) -> bool;
    pub fn retty_term_mouse_tracking(term: *mut c_void) -> bool;
    pub fn retty_term_bracketed_paste(term: *mut c_void) -> bool;
    pub fn retty_term_pwd(term: *mut c_void, out_buf: *mut u8, out_cap: usize) -> usize;
    pub fn retty_term_size(term: *mut c_void, out_cols: *mut u16, out_rows: *mut u16);
    pub fn retty_term_encode_mouse(
        term: *mut c_void,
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
        out_buf: *mut u8,
        out_cap: usize,
    ) -> usize;
    pub fn retty_term_encode_key(
        term: *mut c_void,
        ghostty_key: u32,
        mods: u16,
        consumed_mods: u16,
        utf8: *const u8,
        utf8_len: usize,
        unshifted_cp: u32,
        out_buf: *mut u8,
        out_cap: usize,
    ) -> usize;
    pub fn retty_key_from_name(name: *const u8, len: usize) -> u32;
    pub fn retty_term_from_snapshot(bytes: *const u8, len: usize, scrollback_lines: u32) -> *mut c_void;
}
