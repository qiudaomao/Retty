// Thin C11 bridge between Retty (Rust) and libghostty-vt.
// Compiled by build.rs against the pinned Ghostty headers so every struct layout
// and enum matches libghostty-vt with zero ABI drift on macOS and Windows.

#include <stdbool.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

#include <ghostty/vt.h>

// Packed style flags passed to Rust per cell.
enum {
    RETTY_FLAG_BOLD          = 1u << 0,
    RETTY_FLAG_ITALIC        = 1u << 1,
    RETTY_FLAG_UNDERLINE     = 1u << 2,
    RETTY_FLAG_STRIKETHROUGH = 1u << 3,
    RETTY_FLAG_INVERSE       = 1u << 4,
    RETTY_FLAG_DIM           = 1u << 5,
    RETTY_FLAG_INVISIBLE     = 1u << 6,
    RETTY_FLAG_WIDE          = 1u << 7,
    RETTY_FLAG_SPACER_TAIL   = 1u << 8,
    RETTY_FLAG_FG_CUSTOM     = 1u << 9,
    RETTY_FLAG_BG_CUSTOM     = 1u << 10,
};

typedef struct {
    uint32_t utf8_offset;
    uint16_t utf8_len;
    uint16_t flags;
    uint32_t fg_rgb;
    uint32_t bg_rgb;
} RettyCell;

typedef struct {
    uint32_t image_id;
    uint64_t generation;
    uint8_t  layer; // 0=below_bg, 1=below_text, 2=above_text
    int32_t  z;
    int32_t  viewport_col;
    int32_t  viewport_row;
    uint32_t cell_offset_x;
    uint32_t cell_offset_y;
    uint32_t pixel_width;
    uint32_t pixel_height;
    uint32_t src_x;
    uint32_t src_y;
    uint32_t src_w;
    uint32_t src_h;
} RettyImagePlacement;

typedef struct {
    uint16_t start_col;
    uint16_t start_row;
    uint16_t end_col;
    uint16_t end_row;
    uint8_t  is_selected;
} RettySearchMatch;

typedef struct {
    uint32_t total_matches;
    int32_t  selected_index;
    const RettySearchMatch* matches;
    size_t   match_count;
} RettySearchState;

typedef struct {
    uint16_t cols;
    uint16_t rows;
    uint16_t cursor_x;
    uint16_t cursor_y;
    uint8_t  cursor_visible;
    uint8_t  cursor_style;
    uint8_t  cursor_blinking;
    uint8_t  viewport_active;
    uint32_t scrollback_rows;
    uint32_t viewport_offset;
    uint32_t cell_width_px;
    uint32_t cell_height_px;
    uint32_t default_fg_rgb;
    uint32_t default_bg_rgb;
    uint32_t cursor_rgb;
    const RettyCell* cells;
    size_t cell_count;
    const uint8_t* utf8;
    size_t utf8_len;
    const RettyImagePlacement* images;
    size_t image_count;
} RettyFrame;

#define RETTY_MAX_KITTY_SNAPSHOTS 8

typedef struct {
    uint32_t image_id;
    uint64_t generation;
    uint32_t width;
    uint32_t height;
    uint8_t* bgra;
    size_t bgra_len;
    size_t bgra_cap;
    bool used;
} RettyKittySnapshot;

typedef struct RettyTerm {
    GhosttyTerminal terminal;
    GhosttyRenderState render;
    GhosttyRenderStateRowIterator render_rows;
    GhosttyRenderStateRowCells render_cells;
    GhosttyRenderStateImageIterator render_images;
    GhosttyKeyEncoder key_encoder;
    GhosttyKeyEvent key_event;
    GhosttyMouseEncoder mouse_encoder;
    GhosttyMouseEvent mouse_event;
    GhosttySearch search;
    GhosttyColorRgb palette[256];
    GhosttyColorRgb default_fg;
    GhosttyColorRgb default_bg;
    GhosttyColorRgb default_cursor;

    RettyCell* cells;
    size_t cells_cap;
    uint8_t* utf8;
    size_t utf8_len;
    size_t utf8_cap;
    RettyImagePlacement* images;
    size_t images_len;
    size_t images_cap;
    GhosttySelection* search_sel_buf;
    size_t search_sel_cap;
    RettySearchMatch* search_matches;
    size_t search_matches_len;
    size_t search_matches_cap;

    bool render_held;
    bool render_hold_captured;
    uint64_t render_hold_gen;

    uint32_t cell_w_px;
    uint32_t cell_h_px;

    uint8_t kitty_scan_state; // 0=ground, 1=ESC, 2=APC, 3=hdr, 4=payload, 5=hdr_esc, 6=pay_esc
    bool kitty_cur_more;
    bool kitty_transfer_active;
    uint8_t kitty_hdr_buf[256];
    size_t kitty_hdr_len;
    RettyKittySnapshot kitty_snaps[RETTY_MAX_KITTY_SNAPSHOTS];

    uint8_t sel_granularity; // 0=char, 1=word, 2=line
    bool sel_explicit;       // true for word/line multi-click (1-cell highlight allowed)
    bool sel_dragged;        // true once drag moved away from anchor
    bool sel_has_anchor;     // screen-coord anchor range for word/line drag expansion
    GhosttyPointCoordinate sel_anchor_start;
    GhosttyPointCoordinate sel_anchor_end;
    uint8_t* sel_text_buf;
    size_t sel_text_cap;

    uint8_t* clipboard_buf;
    size_t clipboard_len;
    size_t clipboard_cap;
    bool clipboard_pending;
} RettyTerm;

// Rust-supplied PNG decoder callback for Kitty Graphics Protocol (f=100).
typedef bool (*RettyPngDecodeCb)(
    const uint8_t* png_data,
    size_t png_len,
    uint32_t* out_w,
    uint32_t* out_h,
    uint8_t** out_rgba,
    size_t* out_rgba_len
);

typedef void (*RettyPngFreeCb)(uint8_t* ptr, size_t len);

static RettyPngDecodeCb g_png_decode_cb = NULL;
static RettyPngFreeCb g_png_free_cb = NULL;

static bool ghostty_png_bridge(
    void* userdata,
    const GhosttyAllocator* allocator,
    const uint8_t* data,
    size_t data_len,
    GhosttySysImage* out
) {
    (void)userdata;
    if (!g_png_decode_cb || !g_png_free_cb || !data || data_len == 0 || !out) return false;
    uint32_t w = 0, h = 0;
    uint8_t* rgba = NULL;
    size_t rgba_len = 0;
    if (!g_png_decode_cb(data, data_len, &w, &h, &rgba, &rgba_len) || !rgba || rgba_len == 0) {
        return false;
    }
    uint8_t* dst = (uint8_t*)ghostty_alloc(allocator, rgba_len);
    if (!dst) {
        g_png_free_cb(rgba, rgba_len);
        return false;
    }
    memcpy(dst, rgba, rgba_len);
    g_png_free_cb(rgba, rgba_len);
    out->width = w;
    out->height = h;
    out->data = dst;
    out->data_len = rgba_len;
    return true;
}

void retty_sys_set_png_decoder(RettyPngDecodeCb decode_cb, RettyPngFreeCb free_cb) {
    g_png_decode_cb = decode_cb;
    g_png_free_cb = free_cb;
    GhosttySysDecodePngFn fn = decode_cb ? ghostty_png_bridge : NULL;
    ghostty_sys_set(GHOSTTY_SYS_OPT_DECODE_PNG, &fn);
}

static uint32_t pack_rgb(GhosttyColorRgb c) {
    return ((uint32_t)c.r << 16) | ((uint32_t)c.g << 8) | (uint32_t)c.b;
}

static size_t encode_utf8(uint32_t cp, uint8_t out[4]) {
    if (cp < 0x80) {
        out[0] = (uint8_t)cp;
        return 1;
    }
    if (cp < 0x800) {
        out[0] = (uint8_t)(0xC0 | (cp >> 6));
        out[1] = (uint8_t)(0x80 | (cp & 0x3F));
        return 2;
    }
    if (cp < 0x10000) {
        out[0] = (uint8_t)(0xE0 | (cp >> 12));
        out[1] = (uint8_t)(0x80 | ((cp >> 6) & 0x3F));
        out[2] = (uint8_t)(0x80 | (cp & 0x3F));
        return 3;
    }
    out[0] = (uint8_t)(0xF0 | (cp >> 18));
    out[1] = (uint8_t)(0x80 | ((cp >> 12) & 0x3F));
    out[2] = (uint8_t)(0x80 | ((cp >> 6) & 0x3F));
    out[3] = (uint8_t)(0x80 | (cp & 0x3F));
    return 4;
}

static bool append_utf8_cp(RettyTerm* term, uint32_t cp) {
    uint8_t tmp[4];
    size_t n = encode_utf8(cp, tmp);
    if (term->utf8_len + n > term->utf8_cap) {
        size_t next = term->utf8_cap ? term->utf8_cap * 2 : 8192;
        while (next < term->utf8_len + n) next *= 2;
        uint8_t* grown = (uint8_t*)realloc(term->utf8, next);
        if (!grown) return false;
        term->utf8 = grown;
        term->utf8_cap = next;
    }
    memcpy(term->utf8 + term->utf8_len, tmp, n);
    term->utf8_len += n;
    return true;
}

static bool append_image_placement(RettyTerm* term, const RettyImagePlacement* p) {
    if (term->images_len + 1 > term->images_cap) {
        size_t next = term->images_cap ? term->images_cap * 2 : 8;
        RettyImagePlacement* grown = (RettyImagePlacement*)realloc(term->images, next * sizeof(RettyImagePlacement));
        if (!grown) return false;
        term->images = grown;
        term->images_cap = next;
    }
    term->images[term->images_len++] = *p;
    return true;
}

static void capture_kitty_snapshots_from_render(RettyTerm* term);

static bool is_text_plain_mime(GhosttyString mime) {
    if (!mime.ptr || mime.len == 0) return true;
    static const char kPrefix[] = "text/plain";
    const size_t kPrefixLen = sizeof(kPrefix) - 1;
    if (mime.len < kPrefixLen) return false;
    for (size_t i = 0; i < kPrefixLen; i++) {
        uint8_t c = mime.ptr[i];
        if (c >= 'A' && c <= 'Z') c = (uint8_t)(c - 'A' + 'a');
        if (c != (uint8_t)kPrefix[i]) return false;
    }
    return mime.len == kPrefixLen || mime.ptr[kPrefixLen] == ';';
}

#define RETTY_MAX_CLIPBOARD_WRITE_BYTES (4u * 1024u * 1024u)

static void on_clipboard_write(
    GhosttyTerminal terminal,
    void* userdata,
    const GhosttyClipboardWrite* write
) {
    (void)terminal;
    RettyTerm* term = (RettyTerm*)userdata;
    if (!write) return;
    GhosttyClipboardWriteReply rep = {
        .size = sizeof(rep),
        .result = GHOSTTY_CLIPBOARD_WRITE_RESULT_SUCCESS,
        .remember = write->can_remember,
    };
    if (term && write->contents && write->contents_len > 0) {
        const GhosttyClipboardContent* chosen = NULL;
        for (size_t i = 0; i < write->contents_len; i++) {
            const GhosttyClipboardContent* c = &write->contents[i];
            if (is_text_plain_mime(c->mime)) {
                chosen = c;
                break;
            }
        }
        if (chosen && chosen->data.ptr && chosen->data.len > 0) {
            if (chosen->data.len <= RETTY_MAX_CLIPBOARD_WRITE_BYTES) {
                if (chosen->data.len > term->clipboard_cap) {
                    uint8_t* grown = (uint8_t*)realloc(term->clipboard_buf, chosen->data.len);
                    if (grown) {
                        term->clipboard_buf = grown;
                        term->clipboard_cap = chosen->data.len;
                    }
                }
                if (term->clipboard_buf && term->clipboard_cap >= chosen->data.len) {
                    memcpy(term->clipboard_buf, chosen->data.ptr, chosen->data.len);
                    term->clipboard_len = chosen->data.len;
                    term->clipboard_pending = true;
                } else {
                    rep.result = GHOSTTY_CLIPBOARD_WRITE_RESULT_IO_ERROR;
                    rep.remember = false;
                }
            } else {
                rep.result = GHOSTTY_CLIPBOARD_WRITE_RESULT_INVALID_DATA;
                rep.remember = false;
            }
        }
    }
    if (write->reply) {
        write->reply(write, &rep);
    }
}

static void on_render_hold(GhosttyTerminal terminal, void* userdata, bool held) {
    RettyTerm* term = (RettyTerm*)userdata;
    if (!term) return;
    if (held) {
        if (term->render && ghostty_render_state_update(term->render, terminal) == GHOSTTY_SUCCESS) {
            term->render_hold_captured = true;
            term->render_hold_gen++;
            capture_kitty_snapshots_from_render(term);
        }
        term->render_held = true;
    } else {
        term->render_held = false;
        term->render_hold_captured = false;
    }
}

static bool kitty_header_has_more(const uint8_t* hdr, size_t len) {
    // Match `m=1` as a standalone comma-separated key=value token in Kitty APC control data.
    size_t i = 0;
    while (i < len) {
        size_t start = i;
        while (i < len && hdr[i] != ',') i++;
        size_t tok_len = i - start;
        if (tok_len == 3 && hdr[start] == 'm' && hdr[start + 1] == '=' && hdr[start + 2] == '1') {
            return true;
        }
        if (i < len && hdr[i] == ',') i++;
    }
    return false;
}

static void scan_kitty_transfer(RettyTerm* term, const uint8_t* data, size_t len) {
    size_t i = 0;
    while (i < len) {
        switch (term->kitty_scan_state) {
            case 0: { // ground — fast SIMD scan for next ESC
                const uint8_t* esc = (const uint8_t*)memchr(data + i, 0x1B, len - i);
                if (!esc) return;
                i = (size_t)(esc - data) + 1;
                term->kitty_scan_state = 1;
                break;
            }
            case 1: { // saw ESC
                uint8_t b = data[i++];
                if (b == '_') term->kitty_scan_state = 2;
                else if (b == 0x1B) term->kitty_scan_state = 1;
                else term->kitty_scan_state = 0;
                break;
            }
            case 2: { // saw ESC _
                uint8_t b = data[i++];
                if (b == 'G') {
                    term->kitty_scan_state = 3;
                    term->kitty_hdr_len = 0;
                    term->kitty_cur_more = false;
                } else if (b == 0x1B) {
                    term->kitty_scan_state = 1;
                } else {
                    term->kitty_scan_state = 0;
                }
                break;
            }
            case 3: { // inside Kitty header
                uint8_t b = data[i++];
                if (b == 0x1B) {
                    term->kitty_scan_state = 5;
                } else if (b == ';') {
                    term->kitty_cur_more = kitty_header_has_more(term->kitty_hdr_buf, term->kitty_hdr_len);
                    if (term->kitty_cur_more) term->kitty_transfer_active = true;
                    term->kitty_scan_state = 4;
                } else if (term->kitty_hdr_len < sizeof(term->kitty_hdr_buf)) {
                    term->kitty_hdr_buf[term->kitty_hdr_len++] = b;
                }
                break;
            }
            case 4: { // inside Kitty payload — fast SIMD scan for ESC (ST terminator)
                const uint8_t* esc = (const uint8_t*)memchr(data + i, 0x1B, len - i);
                if (!esc) return;
                i = (size_t)(esc - data) + 1;
                term->kitty_scan_state = 6;
                break;
            }
            case 5: { // saw ESC inside Kitty header
                uint8_t b = data[i++];
                if (b == '\\') {
                    bool more = kitty_header_has_more(term->kitty_hdr_buf, term->kitty_hdr_len);
                    term->kitty_transfer_active = more;
                    term->kitty_scan_state = 0;
                } else if (b == 0x1B) {
                    term->kitty_scan_state = 5;
                } else {
                    term->kitty_scan_state = 3;
                }
                break;
            }
            case 6: { // saw ESC inside Kitty payload
                uint8_t b = data[i++];
                if (b == '\\') {
                    term->kitty_transfer_active = term->kitty_cur_more;
                    term->kitty_scan_state = 0;
                } else if (b == 0x1B) {
                    term->kitty_scan_state = 6;
                } else {
                    term->kitty_scan_state = 4;
                }
                break;
            }
            default:
                term->kitty_scan_state = 0;
                break;
        }
    }
}

static RettyTerm* wrap_terminal(GhosttyTerminal t, uint32_t scrollback_lines) {
    RettyTerm* term = (RettyTerm*)calloc(1, sizeof(RettyTerm));
    if (!term) return NULL;
    term->terminal = t;
    size_t lines = (size_t)scrollback_lines;
    ghostty_terminal_set(t, GHOSTTY_TERMINAL_OPT_SCROLLBACK_MAX_LINES, &lines);
    ghostty_terminal_set(t, GHOSTTY_TERMINAL_OPT_SCROLLBACK_MAX_BYTES, NULL);
    uint64_t kitty_limit = 64ULL * 1024ULL * 1024ULL;
    ghostty_terminal_set(t, GHOSTTY_TERMINAL_OPT_KITTY_IMAGE_STORAGE_LIMIT, &kitty_limit);
    size_t apc_kitty_max = 64ULL * 1024ULL * 1024ULL;
    ghostty_terminal_set(t, GHOSTTY_TERMINAL_OPT_APC_MAX_BYTES_KITTY, &apc_kitty_max);
    uint16_t cols = 0, rows = 0;
    uint32_t wpx = 0, hpx = 0;
    ghostty_terminal_get(t, GHOSTTY_TERMINAL_DATA_COLS, &cols);
    ghostty_terminal_get(t, GHOSTTY_TERMINAL_DATA_ROWS, &rows);
    ghostty_terminal_get(t, GHOSTTY_TERMINAL_DATA_WIDTH_PX, &wpx);
    ghostty_terminal_get(t, GHOSTTY_TERMINAL_DATA_HEIGHT_PX, &hpx);
    term->cell_w_px = (cols > 0 && wpx > 0) ? (wpx / cols) : 0;
    term->cell_h_px = (rows > 0 && hpx > 0) ? (hpx / rows) : 0;
    if (ghostty_render_state_new(NULL, &term->render) != GHOSTTY_SUCCESS) term->render = NULL;
    if (ghostty_render_state_row_iterator_new(NULL, &term->render_rows) != GHOSTTY_SUCCESS) term->render_rows = NULL;
    if (ghostty_render_state_row_cells_new(NULL, &term->render_cells) != GHOSTTY_SUCCESS) term->render_cells = NULL;
    if (ghostty_render_state_image_iterator_new(NULL, &term->render_images) != GHOSTTY_SUCCESS) term->render_images = NULL;
    ghostty_terminal_set(t, GHOSTTY_TERMINAL_OPT_USERDATA, term);
    ghostty_terminal_set(t, GHOSTTY_TERMINAL_OPT_RENDER_HOLD, (const void*)on_render_hold);
    ghostty_terminal_set(t, GHOSTTY_TERMINAL_OPT_CLIPBOARD_WRITE, (const void*)on_clipboard_write);
    GhosttyTerminalModeConfig sync_cfg = {
        .mode = GHOSTTY_MODE_SYNC_OUTPUT,
        .value = false,
    };
    if (ghostty_terminal_get(t, GHOSTTY_TERMINAL_DATA_MODE, &sync_cfg) == GHOSTTY_SUCCESS && sync_cfg.value) {
        term->render_held = true;
    }
    term->default_fg = (GhosttyColorRgb){230, 232, 238};
    term->default_bg = (GhosttyColorRgb){23, 24, 27};
    term->default_cursor = (GhosttyColorRgb){91, 155, 248};
    return term;
}

RettyTerm* retty_term_new(uint16_t cols, uint16_t rows, uint32_t scrollback_lines) {
    GhosttyTerminal t = NULL;
    if (ghostty_terminal_new(NULL, &t, cols, rows) != GHOSTTY_SUCCESS || !t) return NULL;
    ghostty_terminal_resize(t, cols, rows, 8, 16);
    RettyTerm* wrapped = wrap_terminal(t, scrollback_lines);
    if (!wrapped) ghostty_terminal_free(t);
    return wrapped;
}

void retty_term_free(RettyTerm* term) {
    if (!term) return;
    if (term->mouse_event) ghostty_mouse_event_free(term->mouse_event);
    if (term->mouse_encoder) ghostty_mouse_encoder_free(term->mouse_encoder);
    if (term->key_event) ghostty_key_event_free(term->key_event);
    if (term->key_encoder) ghostty_key_encoder_free(term->key_encoder);
    if (term->render_images) ghostty_render_state_image_iterator_free(term->render_images);
    if (term->render_cells) ghostty_render_state_row_cells_free(term->render_cells);
    if (term->render_rows) ghostty_render_state_row_iterator_free(term->render_rows);
    if (term->render) ghostty_render_state_free(term->render);
    if (term->search) ghostty_search_free(term->search);
    if (term->terminal) {
        ghostty_terminal_set(term->terminal, GHOSTTY_TERMINAL_OPT_CLIPBOARD_WRITE, NULL);
        ghostty_terminal_set(term->terminal, GHOSTTY_TERMINAL_OPT_RENDER_HOLD, NULL);
        ghostty_terminal_set(term->terminal, GHOSTTY_TERMINAL_OPT_USERDATA, NULL);
        ghostty_terminal_free(term->terminal);
    }
    for (size_t i = 0; i < RETTY_MAX_KITTY_SNAPSHOTS; i++) {
        free(term->kitty_snaps[i].bgra);
    }
    free(term->cells);
    free(term->utf8);
    free(term->images);
    free(term->search_sel_buf);
    free(term->search_matches);
    free(term->sel_text_buf);
    free(term->clipboard_buf);
    free(term);
}

void retty_term_write(RettyTerm* term, const uint8_t* data, size_t len) {
    if (!term || !data || len == 0) return;
    scan_kitty_transfer(term, data, len);
    ghostty_terminal_vt_write(term->terminal, data, len);
}

bool retty_term_take_clipboard_write(
    RettyTerm* term,
    const uint8_t** out_ptr,
    size_t* out_len
) {
    if (!term || !term->clipboard_pending) return false;
    term->clipboard_pending = false;
    if (out_ptr) *out_ptr = term->clipboard_buf;
    if (out_len) *out_len = term->clipboard_len;
    return true;
}

bool retty_term_is_kitty_transfer_active(RettyTerm* term) {
    if (!term) return false;
    return term->kitty_transfer_active || term->kitty_scan_state >= 3;
}

void retty_term_resize(RettyTerm* term, uint16_t cols, uint16_t rows, uint32_t cell_w_px, uint32_t cell_h_px) {
    if (!term || cols == 0 || rows == 0) return;
    if (cell_w_px > 0) term->cell_w_px = cell_w_px;
    if (cell_h_px > 0) term->cell_h_px = cell_h_px;
    uint32_t eff_w = term->cell_w_px > 0 ? term->cell_w_px : 8;
    uint32_t eff_h = term->cell_h_px > 0 ? term->cell_h_px : 16;
    ghostty_terminal_resize(term->terminal, cols, rows, eff_w, eff_h);
}

void retty_term_cell_pixel_size(RettyTerm* term, uint32_t* out_w, uint32_t* out_h) {
    if (!term) {
        if (out_w) *out_w = 0;
        if (out_h) *out_h = 0;
        return;
    }
    if (out_w) *out_w = term->cell_w_px;
    if (out_h) *out_h = term->cell_h_px;
}

void retty_term_reset(RettyTerm* term) {
    if (!term) return;
    term->sel_granularity = 0;
    term->sel_explicit = false;
    term->sel_dragged = false;
    term->sel_has_anchor = false;
    term->kitty_scan_state = 0;
    term->kitty_cur_more = false;
    term->kitty_transfer_active = false;
    term->clipboard_len = 0;
    term->clipboard_pending = false;
    for (size_t i = 0; i < RETTY_MAX_KITTY_SNAPSHOTS; i++) {
        term->kitty_snaps[i].used = false;
    }
    ghostty_terminal_reset(term->terminal);
}

void retty_term_scroll_delta(RettyTerm* term, int32_t delta_lines) {
    if (!term || delta_lines == 0) return;
    term->render_hold_captured = false;
    GhosttyTerminalScrollViewport sv = {
        .tag = GHOSTTY_SCROLL_VIEWPORT_DELTA,
        .value = {.delta = (intptr_t)delta_lines},
    };
    ghostty_terminal_scroll_viewport(term->terminal, sv);
}

void retty_term_scroll_bottom(RettyTerm* term) {
    if (!term) return;
    term->render_hold_captured = false;
    GhosttyTerminalScrollViewport sv = {.tag = GHOSTTY_SCROLL_VIEWPORT_BOTTOM};
    ghostty_terminal_scroll_viewport(term->terminal, sv);
}

static bool viewport_top_screen_y(GhosttyTerminal terminal, uint32_t* out_y);

void retty_term_scroll_to_offset(RettyTerm* term, uint32_t target_top_row) {
    if (!term || !term->terminal) return;
    size_t sb_rows = 0;
    ghostty_terminal_get(term->terminal, GHOSTTY_TERMINAL_DATA_SCROLLBACK_ROWS, &sb_rows);
    if (target_top_row >= (uint32_t)sb_rows) {
        retty_term_scroll_bottom(term);
        return;
    }
    uint32_t cur_top = (uint32_t)sb_rows;
    if (!viewport_top_screen_y(term->terminal, &cur_top)) return;
    int64_t delta = (int64_t)target_top_row - (int64_t)cur_top;
    if (delta != 0) {
        retty_term_scroll_delta(term, (int32_t)delta);
    }
}

size_t retty_term_hyperlink_at(
    RettyTerm* term,
    uint16_t col,
    uint16_t row,
    uint8_t* out_buf,
    size_t out_cap,
    uint16_t* out_start_col,
    uint16_t* out_end_col
) {
    if (!term || !term->terminal || !out_buf || out_cap == 0) return 0;
    uint16_t cols = 0, rows = 0;
    ghostty_terminal_get(term->terminal, GHOSTTY_TERMINAL_DATA_COLS, &cols);
    ghostty_terminal_get(term->terminal, GHOSTTY_TERMINAL_DATA_ROWS, &rows);
    if (col >= cols || row >= rows) return 0;

    GhosttyPoint pt = {
        .tag = GHOSTTY_POINT_TAG_VIEWPORT,
        .value = {.coordinate = {.x = col, .y = row}},
    };
    GhosttyGridRef ref = {0};
    if (ghostty_terminal_grid_ref(term->terminal, pt, &ref) != GHOSTTY_SUCCESS) return 0;
    size_t len = 0;
    if (ghostty_grid_ref_hyperlink_uri(&ref, out_buf, out_cap, &len) != GHOSTTY_SUCCESS || len == 0) {
        return 0;
    }

    uint16_t sc = col;
    uint16_t ec = col;
    uint8_t probe[2048];
    if (len <= sizeof(probe)) {
        while (sc > 0) {
            GhosttyPoint p = {
                .tag = GHOSTTY_POINT_TAG_VIEWPORT,
                .value = {.coordinate = {.x = (uint16_t)(sc - 1), .y = row}},
            };
            GhosttyGridRef r = {0};
            size_t plen = 0;
            if (ghostty_terminal_grid_ref(term->terminal, p, &r) == GHOSTTY_SUCCESS &&
                ghostty_grid_ref_hyperlink_uri(&r, probe, sizeof(probe), &plen) == GHOSTTY_SUCCESS &&
                plen == len && memcmp(probe, out_buf, len) == 0) {
                sc--;
            } else {
                break;
            }
        }
        while ((uint16_t)(ec + 1) < cols) {
            GhosttyPoint p = {
                .tag = GHOSTTY_POINT_TAG_VIEWPORT,
                .value = {.coordinate = {.x = (uint16_t)(ec + 1), .y = row}},
            };
            GhosttyGridRef r = {0};
            size_t plen = 0;
            if (ghostty_terminal_grid_ref(term->terminal, p, &r) == GHOSTTY_SUCCESS &&
                ghostty_grid_ref_hyperlink_uri(&r, probe, sizeof(probe), &plen) == GHOSTTY_SUCCESS &&
                plen == len && memcmp(probe, out_buf, len) == 0) {
                ec++;
            } else {
                break;
            }
        }
    }
    if (out_start_col) *out_start_col = sc;
    if (out_end_col) *out_end_col = ec;
    return len;
}

bool retty_term_is_render_held(RettyTerm* term) {
    if (!term) return false;
    return term->render_held;
}

uint64_t retty_term_render_hold_gen(RettyTerm* term) {
    if (!term) return 0;
    return term->render_hold_gen;
}

void retty_term_release_render_hold(RettyTerm* term) {
    if (!term) return;
    if (term->terminal) {
        GhosttyTerminalModeConfig sync_cfg = {
            .mode = GHOSTTY_MODE_SYNC_OUTPUT,
            .value = false,
        };
        ghostty_terminal_set(term->terminal, GHOSTTY_TERMINAL_OPT_MODE, &sync_cfg);
    }
    term->render_held = false;
    term->render_hold_captured = false;
}

static bool selection_to_viewport_range(
    GhosttyTerminal terminal,
    uint16_t cols,
    uint16_t rows,
    uint32_t vp_top_screen_y,
    const GhosttySelection* sel,
    uint16_t* out_sc,
    uint16_t* out_sr,
    uint16_t* out_ec,
    uint16_t* out_er
) {
    if (!terminal || !sel || cols == 0 || rows == 0) return false;
    GhosttyPointCoordinate s_scr = {0}, e_scr = {0};
    if (ghostty_terminal_point_from_grid_ref(terminal, &sel->start, GHOSTTY_POINT_TAG_SCREEN, &s_scr) != GHOSTTY_SUCCESS ||
        ghostty_terminal_point_from_grid_ref(terminal, &sel->end, GHOSTTY_POINT_TAG_SCREEN, &e_scr) != GHOSTTY_SUCCESS) {
        return false;
    }
    if (s_scr.y > e_scr.y || (s_scr.y == e_scr.y && s_scr.x > e_scr.x)) {
        GhosttyPointCoordinate tmp = s_scr;
        s_scr = e_scr;
        e_scr = tmp;
    }
    uint32_t vp_bot_screen_y = vp_top_screen_y + (uint32_t)rows - 1;
    if (e_scr.y < vp_top_screen_y || s_scr.y > vp_bot_screen_y) {
        return false;
    }
    uint16_t sc, sr, ec, er;
    if (s_scr.y < vp_top_screen_y) {
        sc = 0;
        sr = 0;
    } else {
        sc = s_scr.x < cols ? s_scr.x : (uint16_t)(cols - 1);
        sr = (uint16_t)(s_scr.y - vp_top_screen_y);
    }
    if (e_scr.y > vp_bot_screen_y) {
        ec = (uint16_t)(cols - 1);
        er = (uint16_t)(rows - 1);
    } else {
        ec = e_scr.x < cols ? e_scr.x : (uint16_t)(cols - 1);
        er = (uint16_t)(e_scr.y - vp_top_screen_y);
    }
    *out_sc = sc;
    *out_sr = sr;
    *out_ec = ec;
    *out_er = er;
    return true;
}

static bool viewport_top_screen_y(GhosttyTerminal terminal, uint32_t* out_y) {
    GhosttyPoint pt = {
        .tag = GHOSTTY_POINT_TAG_VIEWPORT,
        .value = {.coordinate = {.x = 0, .y = 0}},
    };
    GhosttyGridRef ref = {0};
    if (ghostty_terminal_grid_ref(terminal, pt, &ref) != GHOSTTY_SUCCESS) return false;
    GhosttyPointCoordinate scr = {0};
    if (ghostty_terminal_point_from_grid_ref(terminal, &ref, GHOSTTY_POINT_TAG_SCREEN, &scr) != GHOSTTY_SUCCESS) {
        return false;
    }
    *out_y = scr.y;
    return true;
}

bool retty_term_select_word_viewport(
    RettyTerm* term,
    uint16_t col,
    uint16_t row,
    uint16_t* out_sc,
    uint16_t* out_sr,
    uint16_t* out_ec,
    uint16_t* out_er
) {
    if (!term || !term->terminal || !out_sc || !out_sr || !out_ec || !out_er) return false;
    uint16_t cols = 0, rows = 0;
    ghostty_terminal_get(term->terminal, GHOSTTY_TERMINAL_DATA_COLS, &cols);
    ghostty_terminal_get(term->terminal, GHOSTTY_TERMINAL_DATA_ROWS, &rows);
    if (cols == 0 || rows == 0) return false;
    if (col >= cols) col = (uint16_t)(cols - 1);
    if (row >= rows) row = (uint16_t)(rows - 1);

    GhosttyPoint pt = {
        .tag = GHOSTTY_POINT_TAG_VIEWPORT,
        .value = {.coordinate = {.x = col, .y = row}},
    };
    GhosttyGridRef ref = {0};
    if (ghostty_terminal_grid_ref(term->terminal, pt, &ref) != GHOSTTY_SUCCESS) return false;

    GhosttyTerminalSelectWordOptions opts = GHOSTTY_INIT_SIZED(GhosttyTerminalSelectWordOptions);
    opts.ref = ref;
    GhosttySelection sel = GHOSTTY_INIT_SIZED(GhosttySelection);
    if (ghostty_terminal_select_word(term->terminal, &opts, &sel) != GHOSTTY_SUCCESS) return false;

    uint32_t vp_top = 0;
    if (!viewport_top_screen_y(term->terminal, &vp_top)) return false;
    return selection_to_viewport_range(term->terminal, cols, rows, vp_top, &sel, out_sc, out_sr, out_ec, out_er);
}

bool retty_term_select_line_viewport(
    RettyTerm* term,
    uint16_t col,
    uint16_t row,
    uint16_t* out_sc,
    uint16_t* out_sr,
    uint16_t* out_ec,
    uint16_t* out_er
) {
    if (!term || !term->terminal || !out_sc || !out_sr || !out_ec || !out_er) return false;
    uint16_t cols = 0, rows = 0;
    ghostty_terminal_get(term->terminal, GHOSTTY_TERMINAL_DATA_COLS, &cols);
    ghostty_terminal_get(term->terminal, GHOSTTY_TERMINAL_DATA_ROWS, &rows);
    if (cols == 0 || rows == 0) return false;
    if (col >= cols) col = (uint16_t)(cols - 1);
    if (row >= rows) row = (uint16_t)(rows - 1);

    GhosttyPoint pt = {
        .tag = GHOSTTY_POINT_TAG_VIEWPORT,
        .value = {.coordinate = {.x = col, .y = row}},
    };
    GhosttyGridRef ref = {0};
    if (ghostty_terminal_grid_ref(term->terminal, pt, &ref) != GHOSTTY_SUCCESS) return false;

    GhosttyTerminalSelectLineOptions opts = GHOSTTY_INIT_SIZED(GhosttyTerminalSelectLineOptions);
    opts.ref = ref;
    opts.semantic_prompt_boundary = false;
    GhosttySelection sel = GHOSTTY_INIT_SIZED(GhosttySelection);
    if (ghostty_terminal_select_line(term->terminal, &opts, &sel) != GHOSTTY_SUCCESS) return false;

    uint32_t vp_top = 0;
    if (!viewport_top_screen_y(term->terminal, &vp_top)) return false;
    return selection_to_viewport_range(term->terminal, cols, rows, vp_top, &sel, out_sc, out_sr, out_ec, out_er);
}

static int cmp_screen_coord(GhosttyPointCoordinate a, GhosttyPointCoordinate b) {
    if (a.y < b.y) return -1;
    if (a.y > b.y) return 1;
    if (a.x < b.x) return -1;
    if (a.x > b.x) return 1;
    return 0;
}

static bool grid_ref_from_screen_coord(
    GhosttyTerminal terminal,
    GhosttyPointCoordinate coord,
    GhosttyGridRef* out_ref
) {
    GhosttyPoint pt = {
        .tag = GHOSTTY_POINT_TAG_SCREEN,
        .value = {.coordinate = coord},
    };
    return ghostty_terminal_grid_ref(terminal, pt, out_ref) == GHOSTTY_SUCCESS;
}

static bool selection_to_ordered_screen_coords(
    GhosttyTerminal terminal,
    const GhosttySelection* sel,
    GhosttyPointCoordinate* out_s,
    GhosttyPointCoordinate* out_e
) {
    GhosttyPointCoordinate s = {0}, e = {0};
    if (ghostty_terminal_point_from_grid_ref(terminal, &sel->start, GHOSTTY_POINT_TAG_SCREEN, &s) != GHOSTTY_SUCCESS ||
        ghostty_terminal_point_from_grid_ref(terminal, &sel->end, GHOSTTY_POINT_TAG_SCREEN, &e) != GHOSTTY_SUCCESS) {
        return false;
    }
    if (cmp_screen_coord(s, e) > 0) {
        GhosttyPointCoordinate tmp = s;
        s = e;
        e = tmp;
    }
    *out_s = s;
    *out_e = e;
    return true;
}

static bool compute_granularity_selection_at_viewport(
    GhosttyTerminal terminal,
    uint16_t cols,
    uint16_t rows,
    uint16_t col,
    uint16_t row,
    uint8_t granularity,
    GhosttySelection* out_sel
) {
    if (cols == 0 || rows == 0) return false;
    if (col >= cols) col = (uint16_t)(cols - 1);
    if (row >= rows) row = (uint16_t)(rows - 1);

    GhosttyPoint pt = {
        .tag = GHOSTTY_POINT_TAG_VIEWPORT,
        .value = {.coordinate = {.x = col, .y = row}},
    };
    GhosttyGridRef ref = {0};
    if (ghostty_terminal_grid_ref(terminal, pt, &ref) != GHOSTTY_SUCCESS) return false;

    GhosttySelection init = GHOSTTY_INIT_SIZED(GhosttySelection);
    *out_sel = init;
    if (granularity == 1) {
        GhosttyTerminalSelectWordOptions opts = GHOSTTY_INIT_SIZED(GhosttyTerminalSelectWordOptions);
        opts.ref = ref;
        if (ghostty_terminal_select_word(terminal, &opts, out_sel) == GHOSTTY_SUCCESS) {
            return true;
        }
    } else if (granularity == 2) {
        GhosttyTerminalSelectLineOptions opts = GHOSTTY_INIT_SIZED(GhosttyTerminalSelectLineOptions);
        opts.ref = ref;
        opts.semantic_prompt_boundary = false;
        if (ghostty_terminal_select_line(terminal, &opts, out_sel) == GHOSTTY_SUCCESS) {
            return true;
        }
        GhosttyPoint p0 = {.tag = GHOSTTY_POINT_TAG_VIEWPORT, .value = {.coordinate = {.x = 0, .y = row}}};
        GhosttyPoint p1 = {.tag = GHOSTTY_POINT_TAG_VIEWPORT, .value = {.coordinate = {.x = (uint16_t)(cols - 1), .y = row}}};
        if (ghostty_terminal_grid_ref(terminal, p0, &out_sel->start) == GHOSTTY_SUCCESS &&
            ghostty_terminal_grid_ref(terminal, p1, &out_sel->end) == GHOSTTY_SUCCESS) {
            out_sel->rectangle = false;
            return true;
        }
    }
    out_sel->start = ref;
    out_sel->end = ref;
    out_sel->rectangle = false;
    return true;
}

bool retty_term_selection_begin(RettyTerm* term, uint16_t col, uint16_t row, uint8_t granularity) {
    if (!term || !term->terminal) return false;
    uint16_t cols = 0, rows = 0;
    ghostty_terminal_get(term->terminal, GHOSTTY_TERMINAL_DATA_COLS, &cols);
    ghostty_terminal_get(term->terminal, GHOSTTY_TERMINAL_DATA_ROWS, &rows);
    if (cols == 0 || rows == 0) return false;

    GhosttySelection sel = GHOSTTY_INIT_SIZED(GhosttySelection);
    if (!compute_granularity_selection_at_viewport(term->terminal, cols, rows, col, row, granularity, &sel)) {
        return false;
    }

    term->sel_granularity = granularity;
    term->sel_dragged = false;
    term->sel_explicit = (granularity == 1 || granularity == 2);
    term->sel_has_anchor = false;
    if (granularity == 1 || granularity == 2) {
        GhosttyPointCoordinate as = {0}, ae = {0};
        if (selection_to_ordered_screen_coords(term->terminal, &sel, &as, &ae)) {
            term->sel_anchor_start = as;
            term->sel_anchor_end = ae;
            term->sel_has_anchor = true;
        }
    }

    return ghostty_terminal_set(term->terminal, GHOSTTY_TERMINAL_OPT_SELECTION, &sel) == GHOSTTY_SUCCESS;
}

bool retty_term_selection_update(RettyTerm* term, uint16_t col, uint16_t row) {
    if (!term || !term->terminal) return false;
    uint16_t cols = 0, rows = 0;
    ghostty_terminal_get(term->terminal, GHOSTTY_TERMINAL_DATA_COLS, &cols);
    ghostty_terminal_get(term->terminal, GHOSTTY_TERMINAL_DATA_ROWS, &rows);
    if (cols == 0 || rows == 0) return false;
    if (col >= cols) col = (uint16_t)(cols - 1);
    if (row >= rows) row = (uint16_t)(rows - 1);

    if (term->sel_granularity == 0 || !term->sel_has_anchor) {
        GhosttySelection cur = GHOSTTY_INIT_SIZED(GhosttySelection);
        if (ghostty_terminal_get(term->terminal, GHOSTTY_TERMINAL_DATA_SELECTION, &cur) != GHOSTTY_SUCCESS) {
            return false;
        }
        GhosttyPoint pt = {
            .tag = GHOSTTY_POINT_TAG_VIEWPORT,
            .value = {.coordinate = {.x = col, .y = row}},
        };
        GhosttyGridRef end_ref = {0};
        if (ghostty_terminal_grid_ref(term->terminal, pt, &end_ref) != GHOSTTY_SUCCESS) {
            return false;
        }
        GhosttyPointCoordinate s_scr = {0}, e_scr = {0};
        if (ghostty_terminal_point_from_grid_ref(term->terminal, &cur.start, GHOSTTY_POINT_TAG_SCREEN, &s_scr) == GHOSTTY_SUCCESS &&
            ghostty_terminal_point_from_grid_ref(term->terminal, &end_ref, GHOSTTY_POINT_TAG_SCREEN, &e_scr) == GHOSTTY_SUCCESS) {
            if (cmp_screen_coord(s_scr, e_scr) != 0) {
                term->sel_dragged = true;
            }
        }
        cur.end = end_ref;
        cur.rectangle = false;
        return ghostty_terminal_set(term->terminal, GHOSTTY_TERMINAL_OPT_SELECTION, &cur) == GHOSTTY_SUCCESS;
    }

    GhosttySelection target = GHOSTTY_INIT_SIZED(GhosttySelection);
    if (!compute_granularity_selection_at_viewport(term->terminal, cols, rows, col, row, term->sel_granularity, &target)) {
        return false;
    }
    GhosttyPointCoordinate ts = {0}, te = {0};
    if (!selection_to_ordered_screen_coords(term->terminal, &target, &ts, &te)) {
        return false;
    }
    GhosttyPointCoordinate us = cmp_screen_coord(ts, term->sel_anchor_start) < 0 ? ts : term->sel_anchor_start;
    GhosttyPointCoordinate ue = cmp_screen_coord(te, term->sel_anchor_end) > 0 ? te : term->sel_anchor_end;

    GhosttySelection combined = GHOSTTY_INIT_SIZED(GhosttySelection);
    if (!grid_ref_from_screen_coord(term->terminal, us, &combined.start) ||
        !grid_ref_from_screen_coord(term->terminal, ue, &combined.end)) {
        return false;
    }
    combined.rectangle = false;
    term->sel_dragged = true;
    return ghostty_terminal_set(term->terminal, GHOSTTY_TERMINAL_OPT_SELECTION, &combined) == GHOSTTY_SUCCESS;
}

void retty_term_selection_clear(RettyTerm* term) {
    if (!term || !term->terminal) return;
    ghostty_terminal_set(term->terminal, GHOSTTY_TERMINAL_OPT_SELECTION, NULL);
    term->sel_granularity = 0;
    term->sel_explicit = false;
    term->sel_dragged = false;
    term->sel_has_anchor = false;
}

bool retty_term_selection_viewport_range(
    RettyTerm* term,
    uint16_t* out_sc,
    uint16_t* out_sr,
    uint16_t* out_ec,
    uint16_t* out_er
) {
    if (!term || !term->terminal || !out_sc || !out_sr || !out_ec || !out_er) return false;
    if (!term->sel_explicit && !term->sel_dragged) return false;
    GhosttySelection sel = GHOSTTY_INIT_SIZED(GhosttySelection);
    if (ghostty_terminal_get(term->terminal, GHOSTTY_TERMINAL_DATA_SELECTION, &sel) != GHOSTTY_SUCCESS) {
        return false;
    }
    uint16_t cols = 0, rows = 0;
    ghostty_terminal_get(term->terminal, GHOSTTY_TERMINAL_DATA_COLS, &cols);
    ghostty_terminal_get(term->terminal, GHOSTTY_TERMINAL_DATA_ROWS, &rows);
    uint32_t vp_top = 0;
    if (!viewport_top_screen_y(term->terminal, &vp_top)) return false;
    return selection_to_viewport_range(term->terminal, cols, rows, vp_top, &sel, out_sc, out_sr, out_ec, out_er);
}

bool retty_term_selection_text(RettyTerm* term, const uint8_t** out_ptr, size_t* out_len) {
    if (!term || !term->terminal || !out_ptr || !out_len) return false;
    *out_ptr = NULL;
    *out_len = 0;
    if (!term->sel_explicit && !term->sel_dragged) return false;

    GhosttySelection sel = GHOSTTY_INIT_SIZED(GhosttySelection);
    if (ghostty_terminal_get(term->terminal, GHOSTTY_TERMINAL_DATA_SELECTION, &sel) != GHOSTTY_SUCCESS) {
        return false;
    }
    // Ensure start <= end before formatting
    GhosttyPointCoordinate s_scr = {0}, e_scr = {0};
    if (ghostty_terminal_point_from_grid_ref(term->terminal, &sel.start, GHOSTTY_POINT_TAG_SCREEN, &s_scr) == GHOSTTY_SUCCESS &&
        ghostty_terminal_point_from_grid_ref(term->terminal, &sel.end, GHOSTTY_POINT_TAG_SCREEN, &e_scr) == GHOSTTY_SUCCESS &&
        cmp_screen_coord(s_scr, e_scr) > 0) {
        GhosttyGridRef tmp = sel.start;
        sel.start = sel.end;
        sel.end = tmp;
    }

    GhosttyFormatterTerminalOptions opts = GHOSTTY_INIT_SIZED(GhosttyFormatterTerminalOptions);
    opts.emit = GHOSTTY_FORMATTER_FORMAT_PLAIN;
    opts.unwrap = true;
    opts.trim = true;
    opts.selection = &sel;

    GhosttyFormatter fmt = NULL;
    if (ghostty_formatter_terminal_new(NULL, &fmt, term->terminal, opts) != GHOSTTY_SUCCESS || !fmt) {
        return false;
    }

    size_t needed = 0;
    GhosttyResult r = ghostty_formatter_format_buf(fmt, NULL, 0, &needed);
    if (r != GHOSTTY_SUCCESS && r != GHOSTTY_OUT_OF_SPACE) {
        ghostty_formatter_free(fmt);
        return false;
    }
    if (needed == 0) {
        ghostty_formatter_free(fmt);
        return false;
    }
    if (needed > term->sel_text_cap) {
        size_t next = term->sel_text_cap ? term->sel_text_cap * 2 : 4096;
        while (next < needed) next *= 2;
        uint8_t* grown = (uint8_t*)realloc(term->sel_text_buf, next);
        if (!grown) {
            ghostty_formatter_free(fmt);
            return false;
        }
        term->sel_text_buf = grown;
        term->sel_text_cap = next;
    }
    size_t written = 0;
    r = ghostty_formatter_format_buf(fmt, term->sel_text_buf, term->sel_text_cap, &written);
    ghostty_formatter_free(fmt);
    if (r != GHOSTTY_SUCCESS || written == 0) {
        return false;
    }
    *out_ptr = term->sel_text_buf;
    *out_len = written;
    return true;
}

static bool append_search_match(RettyTerm* term, const RettySearchMatch* m) {
    if (term->search_matches_len + 1 > term->search_matches_cap) {
        size_t next = term->search_matches_cap ? term->search_matches_cap * 2 : 32;
        RettySearchMatch* grown = (RettySearchMatch*)realloc(term->search_matches, next * sizeof(RettySearchMatch));
        if (!grown) return false;
        term->search_matches = grown;
        term->search_matches_cap = next;
    }
    term->search_matches[term->search_matches_len++] = *m;
    return true;
}

void retty_term_search_set(RettyTerm* term, const uint8_t* needle, size_t len) {
    if (!term || !term->terminal) return;
    if (!needle || len == 0) {
        if (term->search) {
            ghostty_search_set(term->search, GHOSTTY_SEARCH_OPT_NEEDLE, NULL);
        }
        term->search_matches_len = 0;
        return;
    }
    if (!term->search) {
        if (ghostty_search_new(NULL, &term->search, term->terminal) != GHOSTTY_SUCCESS || !term->search) {
            return;
        }
        GhosttySearchScroll policy = GHOSTTY_SEARCH_SCROLL_IF_NEEDED;
        ghostty_search_set(term->search, GHOSTTY_SEARCH_OPT_SELECT_SCROLL, &policy);
    }
    GhosttyString s = {.ptr = needle, .len = len};
    if (ghostty_search_set(term->search, GHOSTTY_SEARCH_OPT_NEEDLE, &s) != GHOSTTY_SUCCESS) {
        return;
    }
    ghostty_search_run(term->search);
    size_t total = 0;
    if (ghostty_search_get(term->search, GHOSTTY_SEARCH_DATA_TOTAL_MATCHES, &total) == GHOSTTY_SUCCESS && total > 0) {
        size_t sel_idx = 0;
        if (ghostty_search_get(term->search, GHOSTTY_SEARCH_DATA_SELECTED_INDEX, &sel_idx) == GHOSTTY_NO_VALUE) {
            // Ghostty orders matches newest-to-oldest; SELECT_PREV lands on the topmost (1/N) match.
            ghostty_search_set(term->search, GHOSTTY_SEARCH_OPT_SELECT_PREV, NULL);
        }
    }
}

bool retty_term_search_step(RettyTerm* term, bool forward) {
    if (!term || !term->search) return false;
    ghostty_search_run(term->search);
    // Ghostty's SELECT_PREV moves downward (top -> bottom, 1 -> N); SELECT_NEXT moves upward (N -> 1).
    GhosttySearchOption opt = forward ? GHOSTTY_SEARCH_OPT_SELECT_PREV : GHOSTTY_SEARCH_OPT_SELECT_NEXT;
    return ghostty_search_set(term->search, opt, NULL) == GHOSTTY_SUCCESS;
}

bool retty_term_search_state(RettyTerm* term, RettySearchState* out) {
    if (!out) return false;
    out->total_matches = 0;
    out->selected_index = -1;
    out->matches = NULL;
    out->match_count = 0;
    if (!term || !term->terminal || !term->search) return false;

    GhosttyString cur_needle = {0};
    if (ghostty_search_get(term->search, GHOSTTY_SEARCH_DATA_NEEDLE, &cur_needle) != GHOSTTY_SUCCESS ||
        cur_needle.len == 0) {
        return false;
    }

    ghostty_search_run(term->search);

    size_t total = 0;
    if (ghostty_search_get(term->search, GHOSTTY_SEARCH_DATA_TOTAL_MATCHES, &total) == GHOSTTY_SUCCESS) {
        out->total_matches = (uint32_t)total;
    }
    size_t sel_idx = 0;
    if (ghostty_search_get(term->search, GHOSTTY_SEARCH_DATA_SELECTED_INDEX, &sel_idx) == GHOSTTY_SUCCESS &&
        total > 0 && sel_idx < total) {
        // Expose natural top-to-bottom 0-based index (0 = topmost/oldest, total-1 = bottommost/newest).
        out->selected_index = (int32_t)(total - 1 - sel_idx);
    }

    uint16_t cols = 0, rows = 0;
    ghostty_terminal_get(term->terminal, GHOSTTY_TERMINAL_DATA_COLS, &cols);
    ghostty_terminal_get(term->terminal, GHOSTTY_TERMINAL_DATA_ROWS, &rows);
    uint32_t vp_top = 0;
    if (cols == 0 || rows == 0 || !viewport_top_screen_y(term->terminal, &vp_top)) {
        return true;
    }

    bool has_sel = false;
    uint16_t sel_sc = 0, sel_sr = 0, sel_ec = 0, sel_er = 0;
    GhosttySelection sel_match = GHOSTTY_INIT_SIZED(GhosttySelection);
    if (ghostty_search_get(term->search, GHOSTTY_SEARCH_DATA_SELECTED_MATCH, &sel_match) == GHOSTTY_SUCCESS) {
        has_sel = selection_to_viewport_range(
            term->terminal, cols, rows, vp_top, &sel_match, &sel_sc, &sel_sr, &sel_ec, &sel_er
        );
    }

    GhosttySelectionBuffer buf = {
        .ptr = term->search_sel_buf,
        .cap = term->search_sel_cap,
        .len = 0,
    };
    GhosttyResult r = ghostty_search_get(term->search, GHOSTTY_SEARCH_DATA_VIEWPORT_MATCHES, &buf);
    if (r == GHOSTTY_OUT_OF_SPACE && buf.len > 0) {
        size_t need = buf.len;
        GhosttySelection* grown = (GhosttySelection*)realloc(term->search_sel_buf, need * sizeof(GhosttySelection));
        if (!grown) return true;
        term->search_sel_buf = grown;
        term->search_sel_cap = need;
        buf.ptr = term->search_sel_buf;
        buf.cap = term->search_sel_cap;
        buf.len = 0;
        r = ghostty_search_get(term->search, GHOSTTY_SEARCH_DATA_VIEWPORT_MATCHES, &buf);
    }

    term->search_matches_len = 0;
    if (r == GHOSTTY_SUCCESS && buf.len > 0) {
        for (size_t i = 0; i < buf.len; i++) {
            uint16_t sc = 0, sr = 0, ec = 0, er = 0;
            if (selection_to_viewport_range(
                    term->terminal, cols, rows, vp_top, &buf.ptr[i], &sc, &sr, &ec, &er)) {
                RettySearchMatch m = {
                    .start_col = sc,
                    .start_row = sr,
                    .end_col = ec,
                    .end_row = er,
                    .is_selected = (has_sel && sc == sel_sc && sr == sel_sr && ec == sel_ec && er == sel_er) ? 1 : 0,
                };
                append_search_match(term, &m);
            }
        }
    }

    out->matches = term->search_matches;
    out->match_count = term->search_matches_len;
    return true;
}

void retty_term_set_default_colors(RettyTerm* term, uint32_t fg_rgb, uint32_t bg_rgb, uint32_t cursor_rgb) {
    if (!term) return;
    term->default_fg = (GhosttyColorRgb){(uint8_t)(fg_rgb >> 16), (uint8_t)(fg_rgb >> 8), (uint8_t)fg_rgb};
    term->default_bg = (GhosttyColorRgb){(uint8_t)(bg_rgb >> 16), (uint8_t)(bg_rgb >> 8), (uint8_t)bg_rgb};
    term->default_cursor = (GhosttyColorRgb){(uint8_t)(cursor_rgb >> 16), (uint8_t)(cursor_rgb >> 8), (uint8_t)cursor_rgb};
    ghostty_terminal_set(term->terminal, GHOSTTY_TERMINAL_OPT_COLOR_FOREGROUND, &term->default_fg);
    ghostty_terminal_set(term->terminal, GHOSTTY_TERMINAL_OPT_COLOR_BACKGROUND, &term->default_bg);
    ghostty_terminal_set(term->terminal, GHOSTTY_TERMINAL_OPT_COLOR_CURSOR, &term->default_cursor);
}

static bool resolve_style_color(const RettyTerm* term, GhosttyStyleColor color, uint32_t* out_rgb) {
    switch (color.tag) {
        case GHOSTTY_STYLE_COLOR_PALETTE:
            *out_rgb = pack_rgb(term->palette[color.value.palette]);
            return true;
        case GHOSTTY_STYLE_COLOR_RGB:
            *out_rgb = pack_rgb(color.value.rgb);
            return true;
        default:
            return false;
    }
}

bool retty_term_render(RettyTerm* term, RettyFrame* out) {
    if (!term || !out || !term->render || !term->render_rows || !term->render_cells) return false;
    if (!term->render_held || !term->render_hold_captured) {
        if (ghostty_render_state_update(term->render, term->terminal) != GHOSTTY_SUCCESS) return false;
    }

    uint16_t cols = 0, rows = 0;
    ghostty_render_state_get(term->render, GHOSTTY_RENDER_STATE_DATA_COLS, &cols);
    ghostty_render_state_get(term->render, GHOSTTY_RENDER_STATE_DATA_ROWS, &rows);
    size_t total = (size_t)cols * (size_t)rows;
    if (total > term->cells_cap) {
        RettyCell* grown = (RettyCell*)realloc(term->cells, total * sizeof(RettyCell));
        if (!grown) return false;
        term->cells = grown;
        term->cells_cap = total;
    }

    GhosttyRenderStateColors colors = GHOSTTY_INIT_SIZED(GhosttyRenderStateColors);
    if (ghostty_render_state_get(term->render, GHOSTTY_RENDER_STATE_DATA_COLORS, &colors) == GHOSTTY_SUCCESS) {
        memcpy(term->palette, colors.palette, sizeof(term->palette));
        out->default_fg_rgb = pack_rgb(colors.foreground);
        out->default_bg_rgb = pack_rgb(colors.background);
        out->cursor_rgb = colors.cursor_has_value ? pack_rgb(colors.cursor) : pack_rgb(term->default_cursor);
    } else {
        ghostty_terminal_get(term->terminal, GHOSTTY_TERMINAL_DATA_COLOR_PALETTE, term->palette);
        out->default_fg_rgb = pack_rgb(term->default_fg);
        out->default_bg_rgb = pack_rgb(term->default_bg);
        out->cursor_rgb = pack_rgb(term->default_cursor);
    }

    bool cursor_vis = false;
    bool cursor_in_vp = false;
    bool cursor_blink = false;
    uint16_t cx = 0, cy = 0;
    GhosttyRenderStateCursorVisualStyle cstyle = GHOSTTY_RENDER_STATE_CURSOR_VISUAL_STYLE_BLOCK;
    ghostty_render_state_get(term->render, GHOSTTY_RENDER_STATE_DATA_CURSOR_VISIBLE, &cursor_vis);
    ghostty_render_state_get(term->render, GHOSTTY_RENDER_STATE_DATA_CURSOR_VIEWPORT_HAS_VALUE, &cursor_in_vp);
    ghostty_render_state_get(term->render, GHOSTTY_RENDER_STATE_DATA_CURSOR_VIEWPORT_X, &cx);
    ghostty_render_state_get(term->render, GHOSTTY_RENDER_STATE_DATA_CURSOR_VIEWPORT_Y, &cy);
    ghostty_render_state_get(term->render, GHOSTTY_RENDER_STATE_DATA_CURSOR_VISUAL_STYLE, &cstyle);
    ghostty_render_state_get(term->render, GHOSTTY_RENDER_STATE_DATA_CURSOR_BLINKING, &cursor_blink);

    bool active_vp = true;
    size_t sb_rows = 0;
    ghostty_terminal_get(term->terminal, GHOSTTY_TERMINAL_DATA_VIEWPORT_ACTIVE, &active_vp);
    ghostty_terminal_get(term->terminal, GHOSTTY_TERMINAL_DATA_SCROLLBACK_ROWS, &sb_rows);
    uint32_t vp_top = (uint32_t)sb_rows;
    viewport_top_screen_y(term->terminal, &vp_top);

    term->utf8_len = 0;
    memset(term->cells, 0, total * sizeof(RettyCell));

    GhosttyRenderStateRowIterator it = term->render_rows;
    if (ghostty_render_state_get(term->render, GHOSTTY_RENDER_STATE_DATA_ROW_ITERATOR, &it) == GHOSTTY_SUCCESS) {
        uint16_t y = 0;
        uint32_t grapheme[32];
        while (y < rows && ghostty_render_state_row_iterator_next(it)) {
            GhosttyRenderStateRowCells cells = term->render_cells;
            if (ghostty_render_state_row_get(it, GHOSTTY_RENDER_STATE_ROW_DATA_CELLS, &cells) != GHOSTTY_SUCCESS) {
                y++;
                continue;
            }
            uint16_t x = 0;
            while (x < cols && ghostty_render_state_row_cells_next(cells)) {
                RettyCell* dst = &term->cells[(size_t)y * cols + x];
                GhosttyCell raw;
                if (ghostty_render_state_row_cells_get(cells, GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_RAW, &raw) != GHOSTTY_SUCCESS) {
                    x++;
                    continue;
                }

                uint16_t flags = 0;
                GhosttyCellWide wide = GHOSTTY_CELL_WIDE_NARROW;
                ghostty_cell_get(raw, GHOSTTY_CELL_DATA_WIDE, &wide);
                if (wide == GHOSTTY_CELL_WIDE_WIDE) flags |= RETTY_FLAG_WIDE;
                if (wide == GHOSTTY_CELL_WIDE_SPACER_TAIL) flags |= RETTY_FLAG_SPACER_TAIL;

                bool has_style = false;
                ghostty_cell_get(raw, GHOSTTY_CELL_DATA_HAS_STYLING, &has_style);
                if (has_style) {
                    GhosttyStyle s = GHOSTTY_INIT_SIZED(GhosttyStyle);
                    if (ghostty_render_state_row_cells_get(cells, GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_STYLE, &s) == GHOSTTY_SUCCESS) {
                        if (s.bold) flags |= RETTY_FLAG_BOLD;
                        if (s.italic) flags |= RETTY_FLAG_ITALIC;
                        if (s.underline != GHOSTTY_SGR_UNDERLINE_NONE) flags |= RETTY_FLAG_UNDERLINE;
                        if (s.strikethrough) flags |= RETTY_FLAG_STRIKETHROUGH;
                        if (s.inverse) flags |= RETTY_FLAG_INVERSE;
                        if (s.faint) flags |= RETTY_FLAG_DIM;
                        if (s.invisible) flags |= RETTY_FLAG_INVISIBLE;
                        if (resolve_style_color(term, s.fg_color, &dst->fg_rgb)) flags |= RETTY_FLAG_FG_CUSTOM;
                        if (resolve_style_color(term, s.bg_color, &dst->bg_rgb)) flags |= RETTY_FLAG_BG_CUSTOM;
                    }
                }

                GhosttyCellContentTag tag = GHOSTTY_CELL_CONTENT_CODEPOINT;
                ghostty_cell_get(raw, GHOSTTY_CELL_DATA_CONTENT_TAG, &tag);
                if (tag == GHOSTTY_CELL_CONTENT_BG_COLOR_PALETTE) {
                    uint8_t idx = 0;
                    ghostty_cell_get(raw, GHOSTTY_CELL_DATA_COLOR_PALETTE, &idx);
                    dst->bg_rgb = pack_rgb(term->palette[idx]);
                    flags |= RETTY_FLAG_BG_CUSTOM;
                } else if (tag == GHOSTTY_CELL_CONTENT_BG_COLOR_RGB) {
                    GhosttyColorRgb rgb = {0};
                    ghostty_cell_get(raw, GHOSTTY_CELL_DATA_COLOR_RGB, &rgb);
                    dst->bg_rgb = pack_rgb(rgb);
                    flags |= RETTY_FLAG_BG_CUSTOM;
                }

                dst->utf8_offset = (uint32_t)term->utf8_len;
                if (wide != GHOSTTY_CELL_WIDE_SPACER_TAIL && wide != GHOSTTY_CELL_WIDE_SPACER_HEAD) {
                    if (tag == GHOSTTY_CELL_CONTENT_CODEPOINT_GRAPHEME) {
                        uint32_t n = 0;
                        ghostty_render_state_row_cells_get(cells, GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_GRAPHEMES_LEN, &n);
                        if (n > 0 && n <= 32 &&
                            ghostty_render_state_row_cells_get(cells, GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_GRAPHEMES_BUF, grapheme) == GHOSTTY_SUCCESS) {
                            for (uint32_t k = 0; k < n; k++) append_utf8_cp(term, grapheme[k]);
                        }
                    } else if (tag == GHOSTTY_CELL_CONTENT_CODEPOINT) {
                        uint32_t cp = 0;
                        ghostty_cell_get(raw, GHOSTTY_CELL_DATA_CODEPOINT, &cp);
                        if (cp != 0 && cp != ' ') append_utf8_cp(term, cp);
                    }
                }
                dst->utf8_len = (uint16_t)(term->utf8_len - dst->utf8_offset);
                dst->flags = flags;
                x++;
            }
            y++;
        }
    }

    // Collect visible Kitty Graphics Protocol placements
    term->images_len = 0;
    if (term->render_images) {
        GhosttyRenderStateImageIterator img_it = term->render_images;
        if (ghostty_render_state_get(term->render, GHOSTTY_RENDER_STATE_DATA_IMAGE_ITERATOR, &img_it) == GHOSTTY_SUCCESS) {
            while (ghostty_render_state_image_iterator_next(img_it)) {
                GhosttyImageProtocol proto = GHOSTTY_IMAGE_PROTOCOL_KITTY;
                GhosttyRenderStateImageLayer layer = GHOSTTY_RENDER_STATE_IMAGE_LAYER_BELOW_TEXT;
                RettyImagePlacement p = {0};
                GhosttyRenderStateImageData keys[] = {
                    GHOSTTY_RENDER_STATE_IMAGE_DATA_PROTOCOL,
                    GHOSTTY_RENDER_STATE_IMAGE_DATA_IMAGE_ID,
                    GHOSTTY_RENDER_STATE_IMAGE_DATA_IMAGE_GENERATION,
                    GHOSTTY_RENDER_STATE_IMAGE_DATA_LAYER,
                    GHOSTTY_RENDER_STATE_IMAGE_DATA_Z,
                    GHOSTTY_RENDER_STATE_IMAGE_DATA_VIEWPORT_COL,
                    GHOSTTY_RENDER_STATE_IMAGE_DATA_VIEWPORT_ROW,
                    GHOSTTY_RENDER_STATE_IMAGE_DATA_CELL_OFFSET_X,
                    GHOSTTY_RENDER_STATE_IMAGE_DATA_CELL_OFFSET_Y,
                    GHOSTTY_RENDER_STATE_IMAGE_DATA_PIXEL_WIDTH,
                    GHOSTTY_RENDER_STATE_IMAGE_DATA_PIXEL_HEIGHT,
                    GHOSTTY_RENDER_STATE_IMAGE_DATA_SOURCE_X,
                    GHOSTTY_RENDER_STATE_IMAGE_DATA_SOURCE_Y,
                    GHOSTTY_RENDER_STATE_IMAGE_DATA_SOURCE_WIDTH,
                    GHOSTTY_RENDER_STATE_IMAGE_DATA_SOURCE_HEIGHT,
                };
                void* vals[] = {
                    &proto,
                    &p.image_id,
                    &p.generation,
                    &layer,
                    &p.z,
                    &p.viewport_col,
                    &p.viewport_row,
                    &p.cell_offset_x,
                    &p.cell_offset_y,
                    &p.pixel_width,
                    &p.pixel_height,
                    &p.src_x,
                    &p.src_y,
                    &p.src_w,
                    &p.src_h,
                };
                if (ghostty_render_state_image_get_multi(img_it, 15, keys, vals, NULL) == GHOSTTY_SUCCESS &&
                    proto == GHOSTTY_IMAGE_PROTOCOL_KITTY && p.pixel_width > 0 && p.pixel_height > 0) {
                    p.layer = (uint8_t)layer;
                    append_image_placement(term, &p);
                }
            }
        }
    }

    ghostty_render_state_clean(term->render);

    out->cols = cols;
    out->rows = rows;
    out->cursor_x = cx;
    out->cursor_y = cy;
    out->cursor_visible = (cursor_vis && cursor_in_vp) ? 1 : 0;
    out->cursor_style = (uint8_t)cstyle;
    out->cursor_blinking = cursor_blink ? 1 : 0;
    out->viewport_active = active_vp ? 1 : 0;
    out->scrollback_rows = (uint32_t)sb_rows;
    out->viewport_offset = vp_top;
    out->cell_width_px = term->cell_w_px;
    out->cell_height_px = term->cell_h_px;
    out->cells = term->cells;
    out->cell_count = total;
    out->utf8 = term->utf8;
    out->utf8_len = term->utf8_len;
    out->images = term->images;
    out->image_count = term->images_len;
    return true;
}

// Fetch a Kitty image's pixels converted to packed RGBA8 (caller frees *out_rgba with retty_free_bytes).
bool retty_term_copy_kitty_rgba(
    RettyTerm* term,
    uint32_t image_id,
    uint32_t* out_w,
    uint32_t* out_h,
    uint8_t** out_rgba,
    size_t* out_len
) {
    if (!term || !out_w || !out_h || !out_rgba || !out_len) return false;
    GhosttyKittyGraphics storage = NULL;
    if (ghostty_terminal_get(term->terminal, GHOSTTY_TERMINAL_DATA_KITTY_GRAPHICS, &storage) != GHOSTTY_SUCCESS || !storage) {
        return false;
    }
    GhosttyKittyGraphicsImage img = ghostty_kitty_graphics_image(storage, image_id);
    if (!img) return false;

    uint32_t w = 0, h = 0;
    GhosttyKittyImageFormat fmt = GHOSTTY_KITTY_IMAGE_FORMAT_RGBA;
    const uint8_t* ptr = NULL;
    size_t len = 0;
    GhosttyKittyGraphicsImageData keys[] = {
        GHOSTTY_KITTY_IMAGE_DATA_WIDTH,
        GHOSTTY_KITTY_IMAGE_DATA_HEIGHT,
        GHOSTTY_KITTY_IMAGE_DATA_FORMAT,
        GHOSTTY_KITTY_IMAGE_DATA_DATA_PTR,
        GHOSTTY_KITTY_IMAGE_DATA_DATA_LEN,
    };
    void* vals[] = {&w, &h, &fmt, &ptr, &len};
    if (ghostty_kitty_graphics_image_get_multi(img, 5, keys, vals, NULL) != GHOSTTY_SUCCESS || !ptr || w == 0 || h == 0) {
        return false;
    }

    size_t px_count = (size_t)w * (size_t)h;
    size_t rgba_len = px_count * 4;
    uint8_t* dst = (uint8_t*)malloc(rgba_len);
    if (!dst) return false;

    if (fmt == GHOSTTY_KITTY_IMAGE_FORMAT_RGBA && len >= rgba_len) {
        memcpy(dst, ptr, rgba_len);
    } else if (fmt == GHOSTTY_KITTY_IMAGE_FORMAT_RGB && len >= px_count * 3) {
        for (size_t i = 0; i < px_count; i++) {
            dst[i * 4 + 0] = ptr[i * 3 + 0];
            dst[i * 4 + 1] = ptr[i * 3 + 1];
            dst[i * 4 + 2] = ptr[i * 3 + 2];
            dst[i * 4 + 3] = 255;
        }
    } else if (fmt == GHOSTTY_KITTY_IMAGE_FORMAT_GRAY_ALPHA && len >= px_count * 2) {
        for (size_t i = 0; i < px_count; i++) {
            uint8_t g = ptr[i * 2 + 0];
            dst[i * 4 + 0] = g;
            dst[i * 4 + 1] = g;
            dst[i * 4 + 2] = g;
            dst[i * 4 + 3] = ptr[i * 2 + 1];
        }
    } else if (fmt == GHOSTTY_KITTY_IMAGE_FORMAT_GRAY && len >= px_count) {
        for (size_t i = 0; i < px_count; i++) {
            uint8_t g = ptr[i];
            dst[i * 4 + 0] = g;
            dst[i * 4 + 1] = g;
            dst[i * 4 + 2] = g;
            dst[i * 4 + 3] = 255;
        }
    } else {
        free(dst);
        return false;
    }

    *out_w = w;
    *out_h = h;
    *out_rgba = dst;
    *out_len = rgba_len;
    return true;
}

void retty_free_bytes(uint8_t* ptr) {
    free(ptr);
}

bool retty_term_kitty_image_dims(RettyTerm* term, uint32_t image_id, uint32_t* out_w, uint32_t* out_h) {
    if (!term || !out_w || !out_h) return false;
    GhosttyKittyGraphics storage = NULL;
    if (ghostty_terminal_get(term->terminal, GHOSTTY_TERMINAL_DATA_KITTY_GRAPHICS, &storage) != GHOSTTY_SUCCESS || !storage) {
        return false;
    }
    GhosttyKittyGraphicsImage img = ghostty_kitty_graphics_image(storage, image_id);
    if (!img) return false;
    uint32_t w = 0, h = 0;
    GhosttyKittyGraphicsImageData keys[] = {
        GHOSTTY_KITTY_IMAGE_DATA_WIDTH,
        GHOSTTY_KITTY_IMAGE_DATA_HEIGHT,
    };
    void* vals[] = {&w, &h};
    if (ghostty_kitty_graphics_image_get_multi(img, 2, keys, vals, NULL) != GHOSTTY_SUCCESS || w == 0 || h == 0) {
        return false;
    }
    *out_w = w;
    *out_h = h;
    return true;
}

// Single-pass RGBA/RGB/Gray -> packed BGRA8 copy directly into caller-allocated memory (for GPUI RenderImage).
bool retty_term_copy_kitty_bgra_into(
    RettyTerm* term,
    uint32_t image_id,
    uint8_t* dst,
    size_t dst_len
) {
    if (!term || !dst || dst_len == 0) return false;
    GhosttyKittyGraphics storage = NULL;
    if (ghostty_terminal_get(term->terminal, GHOSTTY_TERMINAL_DATA_KITTY_GRAPHICS, &storage) != GHOSTTY_SUCCESS || !storage) {
        return false;
    }
    GhosttyKittyGraphicsImage img = ghostty_kitty_graphics_image(storage, image_id);
    if (!img) return false;

    uint32_t w = 0, h = 0;
    GhosttyKittyImageFormat fmt = GHOSTTY_KITTY_IMAGE_FORMAT_RGBA;
    const uint8_t* ptr = NULL;
    size_t len = 0;
    GhosttyKittyGraphicsImageData keys[] = {
        GHOSTTY_KITTY_IMAGE_DATA_WIDTH,
        GHOSTTY_KITTY_IMAGE_DATA_HEIGHT,
        GHOSTTY_KITTY_IMAGE_DATA_FORMAT,
        GHOSTTY_KITTY_IMAGE_DATA_DATA_PTR,
        GHOSTTY_KITTY_IMAGE_DATA_DATA_LEN,
    };
    void* vals[] = {&w, &h, &fmt, &ptr, &len};
    if (ghostty_kitty_graphics_image_get_multi(img, 5, keys, vals, NULL) != GHOSTTY_SUCCESS || !ptr || w == 0 || h == 0) {
        return false;
    }

    size_t px_count = (size_t)w * (size_t)h;
    size_t bgra_len = px_count * 4;
    if (dst_len < bgra_len) return false;

    if (fmt == GHOSTTY_KITTY_IMAGE_FORMAT_RGBA && len >= bgra_len) {
        for (size_t i = 0; i < px_count; i++) {
            const uint8_t* s = ptr + i * 4;
            uint8_t* d = dst + i * 4;
            d[0] = s[2];
            d[1] = s[1];
            d[2] = s[0];
            d[3] = s[3];
        }
    } else if (fmt == GHOSTTY_KITTY_IMAGE_FORMAT_RGB && len >= px_count * 3) {
        for (size_t i = 0; i < px_count; i++) {
            const uint8_t* s = ptr + i * 3;
            uint8_t* d = dst + i * 4;
            d[0] = s[2];
            d[1] = s[1];
            d[2] = s[0];
            d[3] = 255;
        }
    } else if (fmt == GHOSTTY_KITTY_IMAGE_FORMAT_GRAY_ALPHA && len >= px_count * 2) {
        for (size_t i = 0; i < px_count; i++) {
            uint8_t g = ptr[i * 2 + 0];
            uint8_t* d = dst + i * 4;
            d[0] = g;
            d[1] = g;
            d[2] = g;
            d[3] = ptr[i * 2 + 1];
        }
    } else if (fmt == GHOSTTY_KITTY_IMAGE_FORMAT_GRAY && len >= px_count) {
        for (size_t i = 0; i < px_count; i++) {
            uint8_t g = ptr[i];
            uint8_t* d = dst + i * 4;
            d[0] = g;
            d[1] = g;
            d[2] = g;
            d[3] = 255;
        }
    } else {
        return false;
    }
    return true;
}

static RettyKittySnapshot* find_or_alloc_kitty_snap(RettyTerm* term, uint32_t image_id) {
    for (size_t i = 0; i < RETTY_MAX_KITTY_SNAPSHOTS; i++) {
        if (term->kitty_snaps[i].used && term->kitty_snaps[i].image_id == image_id) {
            return &term->kitty_snaps[i];
        }
    }
    for (size_t i = 0; i < RETTY_MAX_KITTY_SNAPSHOTS; i++) {
        if (!term->kitty_snaps[i].used) {
            return &term->kitty_snaps[i];
        }
    }
    return &term->kitty_snaps[0];
}

// Snapshot visible Kitty image pixels while `term->render` was just updated and the terminal's
// live Kitty storage is still intact (before an incoming Mode 2026 `a=T,m=1,i=N` frame deletes
// `storage[N]` mid-transmission).
static void capture_kitty_snapshots_from_render(RettyTerm* term) {
    if (!term || !term->render || !term->render_images) return;
    GhosttyRenderStateImageIterator img_it = term->render_images;
    if (ghostty_render_state_get(term->render, GHOSTTY_RENDER_STATE_DATA_IMAGE_ITERATOR, &img_it) != GHOSTTY_SUCCESS) {
        return;
    }
    while (ghostty_render_state_image_iterator_next(img_it)) {
        GhosttyImageProtocol proto = GHOSTTY_IMAGE_PROTOCOL_KITTY;
        uint32_t image_id = 0;
        uint64_t generation = 0;
        GhosttyRenderStateImageData keys[] = {
            GHOSTTY_RENDER_STATE_IMAGE_DATA_PROTOCOL,
            GHOSTTY_RENDER_STATE_IMAGE_DATA_IMAGE_ID,
            GHOSTTY_RENDER_STATE_IMAGE_DATA_IMAGE_GENERATION,
        };
        void* vals[] = {&proto, &image_id, &generation};
        if (ghostty_render_state_image_get_multi(img_it, 3, keys, vals, NULL) != GHOSTTY_SUCCESS ||
            proto != GHOSTTY_IMAGE_PROTOCOL_KITTY || image_id == 0) {
            continue;
        }
        RettyKittySnapshot* slot = find_or_alloc_kitty_snap(term, image_id);
        if (slot->used && slot->image_id == image_id && slot->generation == generation && slot->bgra_len > 0) {
            continue;
        }
        uint32_t w = 0, h = 0;
        if (!retty_term_kitty_image_dims(term, image_id, &w, &h)) {
            continue;
        }
        size_t needed = (size_t)w * (size_t)h * 4;
        if (needed == 0 || needed > 64ULL * 1024ULL * 1024ULL) {
            continue;
        }
        if (needed > slot->bgra_cap) {
            uint8_t* grown = (uint8_t*)realloc(slot->bgra, needed);
            if (!grown) continue;
            slot->bgra = grown;
            slot->bgra_cap = needed;
        }
        if (retty_term_copy_kitty_bgra_into(term, image_id, slot->bgra, needed)) {
            slot->image_id = image_id;
            slot->generation = generation;
            slot->width = w;
            slot->height = h;
            slot->bgra_len = needed;
            slot->used = true;
        }
    }
}

bool retty_term_kitty_image_dims_for_gen(
    RettyTerm* term,
    uint32_t image_id,
    uint64_t generation,
    uint32_t* out_w,
    uint32_t* out_h
) {
    if (!term || !out_w || !out_h) return false;
    for (size_t i = 0; i < RETTY_MAX_KITTY_SNAPSHOTS; i++) {
        const RettyKittySnapshot* s = &term->kitty_snaps[i];
        if (s->used && s->image_id == image_id && s->generation == generation && s->bgra_len > 0) {
            *out_w = s->width;
            *out_h = s->height;
            return true;
        }
    }
    return retty_term_kitty_image_dims(term, image_id, out_w, out_h);
}

bool retty_term_copy_kitty_bgra_for_gen_into(
    RettyTerm* term,
    uint32_t image_id,
    uint64_t generation,
    uint8_t* dst,
    size_t dst_len
) {
    if (!term || !dst || dst_len == 0) return false;
    for (size_t i = 0; i < RETTY_MAX_KITTY_SNAPSHOTS; i++) {
        const RettyKittySnapshot* s = &term->kitty_snaps[i];
        if (s->used && s->image_id == image_id && s->generation == generation && s->bgra_len > 0) {
            if (dst_len < s->bgra_len) return false;
            memcpy(dst, s->bgra, s->bgra_len);
            return true;
        }
    }
    return retty_term_copy_kitty_bgra_into(term, image_id, dst, dst_len);
}

bool retty_term_is_alt_screen(RettyTerm* term) {
    if (!term) return false;
    GhosttyTerminalScreen s = GHOSTTY_TERMINAL_SCREEN_PRIMARY;
    ghostty_terminal_get(term->terminal, GHOSTTY_TERMINAL_DATA_ACTIVE_SCREEN, &s);
    return s == GHOSTTY_TERMINAL_SCREEN_ALTERNATE;
}

bool retty_term_mouse_tracking(RettyTerm* term) {
    if (!term) return false;
    bool v = false;
    ghostty_terminal_get(term->terminal, GHOSTTY_TERMINAL_DATA_MOUSE_TRACKING, &v);
    return v;
}

bool retty_term_bracketed_paste(RettyTerm* term) {
    if (!term) return false;
    GhosttyTerminalModeConfig cfg = {
        .mode = GHOSTTY_MODE_BRACKETED_PASTE,
        .value = false,
    };
    if (ghostty_terminal_get(term->terminal, GHOSTTY_TERMINAL_DATA_MODE, &cfg) != GHOSTTY_SUCCESS) {
        return false;
    }
    return cfg.value;
}

size_t retty_term_pwd(RettyTerm* term, uint8_t* out_buf, size_t out_cap) {
    if (!term || !out_buf || out_cap == 0) return 0;
    GhosttyString pwd = {0};
    if (ghostty_terminal_get(term->terminal, GHOSTTY_TERMINAL_DATA_PWD, &pwd) != GHOSTTY_SUCCESS) {
        return 0;
    }
    if (!pwd.ptr || pwd.len == 0) return 0;
    size_t n = pwd.len < out_cap ? pwd.len : out_cap;
    memcpy(out_buf, pwd.ptr, n);
    return n;
}

void retty_term_size(RettyTerm* term, uint16_t* out_cols, uint16_t* out_rows) {
    if (!term) return;
    uint16_t cols = 0, rows = 0;
    ghostty_terminal_get(term->terminal, GHOSTTY_TERMINAL_DATA_COLS, &cols);
    ghostty_terminal_get(term->terminal, GHOSTTY_TERMINAL_DATA_ROWS, &rows);
    if (out_cols) *out_cols = cols;
    if (out_rows) *out_rows = rows;
}

size_t retty_term_encode_mouse(
    RettyTerm* term,
    uint8_t action, // 0=press, 1=release, 2=motion
    uint8_t button, // 0=none/clear, 1=left, 2=right, 3=middle
    uint16_t mods,
    bool any_button_pressed,
    float x_px,
    float y_px,
    uint32_t screen_w_px,
    uint32_t screen_h_px,
    uint32_t cell_w_px,
    uint32_t cell_h_px,
    uint8_t* out_buf,
    size_t out_cap
) {
    if (!term || !out_buf || out_cap == 0 || cell_w_px == 0 || cell_h_px == 0) return 0;
    if (!term->mouse_encoder && ghostty_mouse_encoder_new(NULL, &term->mouse_encoder) != GHOSTTY_SUCCESS) return 0;
    if (!term->mouse_event && ghostty_mouse_event_new(NULL, &term->mouse_event) != GHOSTTY_SUCCESS) return 0;

    ghostty_mouse_encoder_setopt_from_terminal(term->mouse_encoder, term->terminal);
    GhosttyMouseEncoderSize sz = GHOSTTY_INIT_SIZED(GhosttyMouseEncoderSize);
    sz.screen_width = screen_w_px;
    sz.screen_height = screen_h_px;
    sz.cell_width = cell_w_px;
    sz.cell_height = cell_h_px;
    ghostty_mouse_encoder_setopt(term->mouse_encoder, GHOSTTY_MOUSE_ENCODER_OPT_SIZE, &sz);
    ghostty_mouse_encoder_setopt(term->mouse_encoder, GHOSTTY_MOUSE_ENCODER_OPT_ANY_BUTTON_PRESSED, &any_button_pressed);

    ghostty_mouse_event_set_action(term->mouse_event, (GhosttyMouseAction)action);
    if (button == 0) {
        ghostty_mouse_event_clear_button(term->mouse_event);
    } else {
        ghostty_mouse_event_set_button(term->mouse_event, (GhosttyMouseButton)button);
    }
    ghostty_mouse_event_set_mods(term->mouse_event, (GhosttyMods)mods);
    GhosttyMousePosition pos = {.x = x_px, .y = y_px};
    ghostty_mouse_event_set_position(term->mouse_event, pos);

    size_t written = 0;
    GhosttyResult r = ghostty_mouse_encoder_encode(term->mouse_encoder, term->mouse_event, (char*)out_buf, out_cap, &written);
    return r == GHOSTTY_SUCCESS ? written : 0;
}

size_t retty_term_encode_key(
    RettyTerm* term,
    uint32_t ghostty_key,
    uint16_t mods,
    uint16_t consumed_mods,
    const uint8_t* utf8,
    size_t utf8_len,
    uint32_t unshifted_cp,
    uint8_t* out_buf,
    size_t out_cap
) {
    if (!term || !out_buf || out_cap == 0) return 0;
    if (!term->key_encoder && ghostty_key_encoder_new(NULL, &term->key_encoder) != GHOSTTY_SUCCESS) return 0;
    if (!term->key_event && ghostty_key_event_new(NULL, &term->key_event) != GHOSTTY_SUCCESS) return 0;
    ghostty_key_encoder_setopt_from_terminal(term->key_encoder, term->terminal);
    GhosttyOptionAsAlt alt = GHOSTTY_OPTION_AS_ALT_TRUE;
    ghostty_key_encoder_setopt(term->key_encoder, GHOSTTY_KEY_ENCODER_OPT_MACOS_OPTION_AS_ALT, &alt);

    ghostty_key_event_set_action(term->key_event, GHOSTTY_KEY_ACTION_PRESS);
    ghostty_key_event_set_key(term->key_event, (GhosttyKey)ghostty_key);
    ghostty_key_event_set_mods(term->key_event, (GhosttyMods)mods);
    ghostty_key_event_set_consumed_mods(term->key_event, (GhosttyMods)consumed_mods);
    ghostty_key_event_set_utf8(term->key_event, utf8_len ? (const char*)utf8 : NULL, utf8_len);
    ghostty_key_event_set_unshifted_codepoint(term->key_event, unshifted_cp);

    size_t written = 0;
    GhosttyResult r = ghostty_key_encoder_encode(term->key_encoder, term->key_event, (char*)out_buf, out_cap, &written);
    ghostty_key_event_set_utf8(term->key_event, NULL, 0);
    return r == GHOSTTY_SUCCESS ? written : 0;
}

uint32_t retty_key_from_name(const char* name, size_t len) {
    if (!name || len == 0) return GHOSTTY_KEY_UNIDENTIFIED;
    if (len == 1) {
        char c = name[0];
        if (c >= 'A' && c <= 'Z') c = (char)(c - 'A' + 'a');
        if (c >= 'a' && c <= 'z') return (uint32_t)(GHOSTTY_KEY_A + (c - 'a'));
        if (c >= '0' && c <= '9') return (uint32_t)(GHOSTTY_KEY_DIGIT_0 + (c - '0'));
        switch (c) {
            case '`': return GHOSTTY_KEY_BACKQUOTE;
            case '\\': return GHOSTTY_KEY_BACKSLASH;
            case '[': return GHOSTTY_KEY_BRACKET_LEFT;
            case ']': return GHOSTTY_KEY_BRACKET_RIGHT;
            case ',': return GHOSTTY_KEY_COMMA;
            case '=': return GHOSTTY_KEY_EQUAL;
            case '-': return GHOSTTY_KEY_MINUS;
            case '.': return GHOSTTY_KEY_PERIOD;
            case '\'': return GHOSTTY_KEY_QUOTE;
            case ';': return GHOSTTY_KEY_SEMICOLON;
            case '/': return GHOSTTY_KEY_SLASH;
            case ' ': return GHOSTTY_KEY_SPACE;
            default: return GHOSTTY_KEY_UNIDENTIFIED;
        }
    }
    #define MATCH(lit, val) if (len == sizeof(lit) - 1 && memcmp(name, lit, sizeof(lit) - 1) == 0) return (val)
    MATCH("backspace", GHOSTTY_KEY_BACKSPACE);
    MATCH("enter", GHOSTTY_KEY_ENTER);
    MATCH("return", GHOSTTY_KEY_ENTER);
    MATCH("space", GHOSTTY_KEY_SPACE);
    MATCH("tab", GHOSTTY_KEY_TAB);
    MATCH("delete", GHOSTTY_KEY_DELETE);
    MATCH("end", GHOSTTY_KEY_END);
    MATCH("home", GHOSTTY_KEY_HOME);
    MATCH("insert", GHOSTTY_KEY_INSERT);
    MATCH("pagedown", GHOSTTY_KEY_PAGE_DOWN);
    MATCH("pageup", GHOSTTY_KEY_PAGE_UP);
    MATCH("down", GHOSTTY_KEY_ARROW_DOWN);
    MATCH("left", GHOSTTY_KEY_ARROW_LEFT);
    MATCH("right", GHOSTTY_KEY_ARROW_RIGHT);
    MATCH("up", GHOSTTY_KEY_ARROW_UP);
    MATCH("escape", GHOSTTY_KEY_ESCAPE);
    MATCH("f1", GHOSTTY_KEY_F1);
    MATCH("f2", GHOSTTY_KEY_F2);
    MATCH("f3", GHOSTTY_KEY_F3);
    MATCH("f4", GHOSTTY_KEY_F4);
    MATCH("f5", GHOSTTY_KEY_F5);
    MATCH("f6", GHOSTTY_KEY_F6);
    MATCH("f7", GHOSTTY_KEY_F7);
    MATCH("f8", GHOSTTY_KEY_F8);
    MATCH("f9", GHOSTTY_KEY_F9);
    MATCH("f10", GHOSTTY_KEY_F10);
    MATCH("f11", GHOSTTY_KEY_F11);
    MATCH("f12", GHOSTTY_KEY_F12);
    #undef MATCH
    return GHOSTTY_KEY_UNIDENTIFIED;
}

RettyTerm* retty_term_from_snapshot(const uint8_t* bytes, size_t len, uint32_t scrollback_lines) {
    if (!bytes || len < 10 || memcmp(bytes, "GHOSTSNP", 8) != 0) return NULL;
    GhosttySnapshotDecoder decoder = NULL;
    if (ghostty_snapshot_decoder_new_buf(NULL, &decoder, bytes, len) != GHOSTTY_SUCCESS || !decoder) return NULL;
    bool compress = true;
    ghostty_snapshot_decoder_set(decoder, GHOSTTY_SNAPSHOT_DECODER_OPT_COMPRESS_HISTORY, &compress);
    uint64_t kitty_limit = 64ULL * 1024ULL * 1024ULL;
    ghostty_snapshot_decoder_set(decoder, GHOSTTY_SNAPSHOT_DECODER_OPT_KITTY_IMAGE_STORAGE_LIMIT, &kitty_limit);
    GhosttyTerminal t = NULL;
    GhosttyResult r = ghostty_snapshot_decoder_decode(decoder, &t);
    ghostty_snapshot_decoder_free(decoder);
    if (r != GHOSTTY_SUCCESS || !t) {
        if (t) ghostty_terminal_free(t);
        return NULL;
    }
    RettyTerm* wrapped = wrap_terminal(t, scrollback_lines);
    if (!wrapped) ghostty_terminal_free(t);
    return wrapped;
}
