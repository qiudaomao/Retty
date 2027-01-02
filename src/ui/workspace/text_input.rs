use super::*;
#[cfg(not(target_os = "macos"))]
use gpui::{anchored, deferred};
use gpui::{fill, point, size, HighlightStyle, StyledText, TextLayout, UnderlineStyle};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum NativeTextMenuAction {
    Cut,
    Copy,
    Paste,
    SelectAll,
    CopyBlock,
}

#[cfg(target_os = "macos")]
extern "C" {
    fn retty_macos_popup_text_menu(
        flags: u32,
        callback: extern "C" fn(i32, *mut std::ffi::c_void),
        user_data: *mut std::ffi::c_void,
    );
}

#[cfg(target_os = "macos")]
extern "C" fn macos_text_menu_trampoline(action_id: i32, user_data: *mut std::ffi::c_void) {
    if user_data.is_null() {
        return;
    }
    let tx = unsafe { Box::from_raw(user_data as *mut async_channel::Sender<Option<NativeTextMenuAction>>) };
    let action = match action_id {
        1 => Some(NativeTextMenuAction::Cut),
        2 => Some(NativeTextMenuAction::Copy),
        3 => Some(NativeTextMenuAction::Paste),
        4 => Some(NativeTextMenuAction::SelectAll),
        5 => Some(NativeTextMenuAction::CopyBlock),
        _ => None,
    };
    let _ = tx.try_send(action);
}

/// Pop up a genuine native macOS `NSMenu` for editable inputs or read-only Chat text.
/// Returns a channel receiving the chosen action (or `None` if dismissed).
#[cfg(target_os = "macos")]
pub(super) fn popup_native_macos_text_menu(
    editable: bool,
    has_selection: bool,
    can_paste: bool,
    has_text: bool,
    is_zh: bool,
) -> async_channel::Receiver<Option<NativeTextMenuAction>> {
    let (tx, rx) = async_channel::bounded(1);
    let mut flags: u32 = 0;
    if editable {
        flags |= 1 << 0;
    }
    if has_selection {
        flags |= 1 << 1;
    }
    if can_paste {
        flags |= 1 << 2;
    }
    if has_text {
        flags |= 1 << 3;
    }
    if is_zh {
        flags |= 1 << 4;
    }
    let ptr = Box::into_raw(Box::new(tx)) as *mut std::ffi::c_void;
    unsafe {
        retty_macos_popup_text_menu(flags, macos_text_menu_trampoline, ptr);
    }
    rx
}

/// Reusable IME-capable single-line or multi-line text input with full cursor, selection,
/// double-click word selection, triple-click line selection, macOS Emacs/Cocoa line bindings
/// (`^A`/`^E`/`^K`/`^U`/`^W`/`^B`/`^F`/`^P`/`^N`/`^H`/`^D`), Cmd/Option/Ctrl word & line
/// navigation, `Shift+Enter` newlines (in multiline mode), right-click native text menu
/// (genuine macOS `NSMenu` on macOS, floating GPUI context menu on Windows/Linux),
/// optional password masking, and paste hooks.
pub(super) struct TextInputView {
    pub(super) id: SharedString,
    pub(super) text: String,
    pub(super) anchor: usize,
    pub(super) cursor: usize,
    pub(super) marked_text: Option<String>,
    pub(super) placeholder: SharedString,
    pub(super) theme: Theme,
    pub(super) lang: Lang,
    pub(super) height: f32,
    pub(super) font_size: f32,
    pub(super) borderless: bool,
    pub(super) multiline: bool,
    pub(super) max_lines: usize,
    pub(super) masked: bool,
    pub(super) revealed: bool,
    pub(super) reveal_label: SharedString,
    pub(super) hide_label: SharedString,
    pub(super) mouse_selecting: bool,
    pub(super) focus_handle: FocusHandle,
    pub(super) bounds: Rc<Cell<Bounds<Pixels>>>,
    pub(super) last_shaped: Rc<RefCell<Option<ShapedLine>>>,
    pub(super) multiline_layout: Rc<RefCell<Option<TextLayout>>>,
    pub(super) scroll_x: Cell<f32>,
    pub(super) scroll_handle: ScrollHandle,
    pub(super) preferred_x: Option<Pixels>,
    #[cfg(not(target_os = "macos"))]
    pub(super) text_menu_pos: Option<Point<Pixels>>,
    pub(super) on_change: Option<Rc<dyn Fn(String, &mut Window, &mut gpui::App)>>,
    pub(super) on_submit: Option<Rc<dyn Fn(String, &mut Window, &mut gpui::App)>>,
    pub(super) on_shift_submit: Option<Rc<dyn Fn(String, &mut Window, &mut gpui::App)>>,
    pub(super) on_cancel: Option<Rc<dyn Fn(&mut Window, &mut gpui::App)>>,
    pub(super) on_tab: Option<Rc<dyn Fn(bool, &mut Window, &mut gpui::App)>>,
    pub(super) on_paste: Option<Box<dyn Fn(&mut Window, &mut gpui::App) -> bool>>,
    pub(super) on_arrow_up_down: Option<Box<dyn Fn(bool, &mut Window, &mut gpui::App) -> bool>>,
    pub(super) on_focus: Option<Rc<dyn Fn(&mut Window, &mut gpui::App)>>,
}

impl TextInputView {
    pub(super) fn new_input(
        id: impl Into<SharedString>,
        initial: String,
        placeholder: impl Into<SharedString>,
        theme: Theme,
        select_all: bool,
        cx: &mut Context<Self>,
    ) -> Self {
        let len = initial.len();
        Self {
            id: id.into(),
            text: initial,
            anchor: if select_all { 0 } else { len },
            cursor: len,
            marked_text: None,
            placeholder: placeholder.into(),
            theme,
            lang: Lang::En,
            height: 30.0,
            font_size: 12.0,
            borderless: false,
            multiline: false,
            max_lines: 6,
            masked: false,
            revealed: false,
            reveal_label: "Show".into(),
            hide_label: "Hide".into(),
            mouse_selecting: false,
            focus_handle: cx.focus_handle(),
            bounds: Rc::new(Cell::new(Bounds::default())),
            last_shaped: Rc::new(RefCell::new(None)),
            multiline_layout: Rc::new(RefCell::new(None)),
            scroll_x: Cell::new(0.0),
            scroll_handle: ScrollHandle::new(),
            preferred_x: None,
            #[cfg(not(target_os = "macos"))]
            text_menu_pos: None,
            on_change: None,
            on_submit: None,
            on_shift_submit: None,
            on_cancel: None,
            on_tab: None,
            on_paste: None,
            on_arrow_up_down: None,
            on_focus: None,
        }
    }

    pub(super) fn is_hidden_password(&self) -> bool {
        self.masked && !self.revealed
    }

    pub(super) fn display_text(&self) -> String {
        if self.is_hidden_password() {
            "•".repeat(self.text.chars().count())
        } else {
            self.text.clone()
        }
    }

    pub(super) fn text_byte_to_display_byte(&self, byte_idx: usize) -> usize {
        let clamped = byte_idx.min(self.text.len());
        if self.is_hidden_password() {
            self.text[..clamped].chars().count() * "•".len()
        } else {
            clamped
        }
    }

    pub(super) fn display_byte_to_text_byte(&self, disp_idx: usize) -> usize {
        if self.is_hidden_password() {
            let bullet_len = "•".len();
            let char_idx = disp_idx / bullet_len;
            self.text
                .char_indices()
                .nth(char_idx)
                .map(|(i, _)| i)
                .unwrap_or(self.text.len())
        } else {
            snap_char_boundary_str(&self.text, disp_idx)
        }
    }

    pub(super) fn byte_index_for_point(&self, pos: Point<Pixels>) -> usize {
        if self.multiline && !self.is_hidden_password() {
            let maybe_layout = self.multiline_layout.borrow().clone();
        if let Some(layout) = maybe_layout {
                let raw = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    match layout.index_for_position(pos) {
                        Ok(ix) | Err(ix) => ix,
                    }
                }))
                .unwrap_or(self.text.len());
                return snap_char_boundary_str(&self.text, raw);
            }
            return self.text.len();
        }
        self.byte_index_for_x(pos.x)
    }

    pub(super) fn byte_index_for_x(&self, window_x: Pixels) -> usize {
        let bounds = self.bounds.get();
        let pad_l = if self.borderless { 0.0 } else { 10.0 };
        let local_x = (f32::from(window_x - bounds.origin.x) - pad_l + self.scroll_x.get()).max(0.0);
        if let Some(ref shaped) = *self.last_shaped.borrow() {
            let disp_idx = shaped.closest_index_for_x(px(local_x));
            return self.display_byte_to_text_byte(disp_idx);
        }
        self.text.len()
    }

    pub(super) fn selection_range(&self) -> std::ops::Range<usize> {
        let a = self.anchor.min(self.text.len());
        let c = self.cursor.min(self.text.len());
        a.min(c)..a.max(c)
    }

    pub(super) fn has_selection(&self) -> bool {
        self.anchor != self.cursor
    }

    pub(super) fn prev_char_boundary(&self, idx: usize) -> usize {
        self.text[..idx.min(self.text.len())]
            .char_indices()
            .next_back()
            .map(|(i, _)| i)
            .unwrap_or(0)
    }

    pub(super) fn next_char_boundary(&self, idx: usize) -> usize {
        let clamped = idx.min(self.text.len());
        self.text[clamped..]
            .chars()
            .next()
            .map(|c| clamped + c.len_utf8())
            .unwrap_or(self.text.len())
    }

    pub(super) fn line_start_at(&self, idx: usize) -> usize {
        let clamped = snap_char_boundary_str(&self.text, idx);
        match self.text[..clamped].rfind('\n') {
            Some(nl) => nl + 1,
            None => 0,
        }
    }

    pub(super) fn line_end_at(&self, idx: usize) -> usize {
        let clamped = snap_char_boundary_str(&self.text, idx);
        match self.text[clamped..].find('\n') {
            Some(rel) => clamped + rel,
            None => self.text.len(),
        }
    }

    pub(super) fn prev_word_boundary(&self, idx: usize) -> usize {
        let clamped = snap_char_boundary_str(&self.text, idx);
        let slice = &self.text[..clamped];
        let mut iter = slice.char_indices().rev().peekable();
        if let Some(&(_, '\n')) = iter.peek() {
            return iter.next().map(|(i, _)| i).unwrap_or(0);
        }
        while let Some(&(_, c)) = iter.peek() {
            if c.is_whitespace() && c != '\n' {
                iter.next();
            } else {
                break;
            }
        }
        if let Some(&(_, '\n')) = iter.peek() {
            return iter.next().map(|(i, _)| i + 1).unwrap_or(0);
        }
        let mut pos = 0;
        let mut started_cls: Option<u8> = None;
        for (i, c) in iter {
            let cls = char_word_class(c);
            if let Some(first) = started_cls {
                if cls != first {
                    pos = i + c.len_utf8();
                    break;
                }
            } else {
                started_cls = Some(cls);
            }
            pos = i;
        }
        pos
    }

    pub(super) fn next_word_boundary(&self, idx: usize) -> usize {
        let clamped = snap_char_boundary_str(&self.text, idx);
        let slice = &self.text[clamped..];
        let mut iter = slice.char_indices().peekable();
        if let Some(&(_, '\n')) = iter.peek() {
            return clamped + 1;
        }
        while let Some(&(_, c)) = iter.peek() {
            if c.is_whitespace() && c != '\n' {
                iter.next();
            } else {
                break;
            }
        }
        let mut started_cls: Option<u8> = None;
        for (i, c) in iter {
            if c == '\n' {
                return clamped + i;
            }
            let cls = char_word_class(c);
            if let Some(first) = started_cls {
                if cls != first {
                    return clamped + i;
                }
            } else {
                started_cls = Some(cls);
            }
        }
        self.text.len()
    }

    pub(super) fn select_word_at(&mut self, idx: usize) {
        let (ws, we) = input_word_bounds_at(&self.text, idx);
        self.anchor = ws;
        self.cursor = we;
        self.preferred_x = None;
    }

    pub(super) fn select_line_at(&mut self, idx: usize) {
        if self.multiline {
            let ls = self.line_start_at(idx);
            let le = self.line_end_at(idx);
            self.anchor = ls;
            self.cursor = le;
        } else {
            self.select_all();
        }
        self.preferred_x = None;
    }

    pub(super) fn move_vertical_line(&mut self, down: bool, extend_selection: bool) -> bool {
        if !self.multiline {
            return false;
        }
        let line_h = px((self.font_size * 1.42).round().max(16.0));
        let maybe_layout = self.multiline_layout.borrow().clone();
        if let Some(layout) = maybe_layout {
            let cur_pos = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                layout.position_for_index(self.cursor)
            }))
            .ok()
            .flatten();
            if let Some(cp) = cur_pos {
                let target_x = self.preferred_x.unwrap_or(cp.x);
                self.preferred_x = Some(target_x);
                let target_y = if down {
                    cp.y + line_h + px(2.0)
                } else {
                    cp.y - px(2.0)
                };
                let next_idx = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    match layout.index_for_position(point(target_x, target_y)) {
                        Ok(ix) | Err(ix) => ix,
                    }
                }))
                .unwrap_or(self.cursor);
                let snapped = snap_char_boundary_str(&self.text, next_idx);
                if snapped == self.cursor {
                    // Already on top/bottom visual line -> jump to start/end like native macOS NSTextView
                    let edge = if down { self.text.len() } else { 0 };
                    self.move_cursor_keep_pref_x(edge, extend_selection);
                } else {
                    self.move_cursor_keep_pref_x(snapped, extend_selection);
                }
                return true;
            }
        }
        // Fallback using logical lines
        if down {
            let le = self.line_end_at(self.cursor);
            let target = if le < self.text.len() { le + 1 } else { self.text.len() };
            self.move_cursor(target, extend_selection);
        } else {
            let ls = self.line_start_at(self.cursor);
            let target = if ls > 0 { self.line_start_at(ls - 1) } else { 0 };
            self.move_cursor(target, extend_selection);
        }
        true
    }

    pub(super) fn byte_to_utf16(&self, byte_idx: usize) -> usize {
        self.text[..byte_idx.min(self.text.len())]
            .encode_utf16()
            .count()
    }

    pub(super) fn utf16_to_byte(&self, utf16_idx: usize) -> usize {
        let mut u16_count = 0usize;
        for (byte_idx, ch) in self.text.char_indices() {
            if u16_count >= utf16_idx {
                return byte_idx;
            }
            u16_count += ch.len_utf16();
        }
        self.text.len()
    }

    pub(super) fn delete_selection(&mut self) -> bool {
        let range = self.selection_range();
        if range.is_empty() {
            return false;
        }
        self.text.replace_range(range.clone(), "");
        self.cursor = range.start;
        self.anchor = range.start;
        self.preferred_x = None;
        true
    }

    pub(super) fn sanitize_incoming(&self, incoming: &str) -> String {
        if self.multiline {
            let normalized = incoming.replace("\r\n", "\n").replace('\r', "\n");
            normalized
                .chars()
                .filter(|&c| !c.is_control() || c == '\n' || c == '\t')
                .collect()
        } else {
            incoming.chars().filter(|c| !c.is_control()).collect()
        }
    }

    pub(super) fn insert_text(&mut self, incoming: &str) {
        let clean = self.sanitize_incoming(incoming);
        let range = self.selection_range();
        self.text.replace_range(range.clone(), &clean);
        let new_pos = range.start + clean.len();
        self.cursor = new_pos;
        self.anchor = new_pos;
        self.preferred_x = None;
    }

    pub(super) fn insert_newline(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(m) = self.marked_text.take() {
            self.insert_text(&m);
        }
        self.insert_text("\n");
        self.emit_change(window, cx);
        cx.notify();
    }

    pub(super) fn select_all(&mut self) {
        self.anchor = 0;
        self.cursor = self.text.len();
        self.preferred_x = None;
    }

    pub(super) fn set_text(&mut self, text: String, cx: &mut Context<Self>) {
        let len = text.len();
        self.text = text;
        self.cursor = len;
        self.anchor = len;
        self.marked_text = None;
        self.scroll_x.set(0.0);
        self.preferred_x = None;
        cx.notify();
    }

    pub(super) fn move_cursor(&mut self, pos: usize, extend_selection: bool) {
        let clamped = snap_char_boundary_str(&self.text, pos);
        self.cursor = clamped;
        if !extend_selection {
            self.anchor = clamped;
        }
        self.preferred_x = None;
    }

    fn move_cursor_keep_pref_x(&mut self, pos: usize, extend_selection: bool) {
        let clamped = snap_char_boundary_str(&self.text, pos);
        self.cursor = clamped;
        if !extend_selection {
            self.anchor = clamped;
        }
    }

    pub(super) fn emit_change(&self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(cb) = self.on_change.as_ref().map(Rc::clone) {
            let text = self.text.clone();
            window.defer(cx, move |window, cx| {
                cb(text, window, cx);
            });
        }
    }

    fn emit_focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(cb) = self.on_focus.as_ref().map(Rc::clone) {
            window.defer(cx, move |window, cx| {
                cb(window, cx);
            });
        }
    }

    pub(super) fn copy_selected_to_clipboard(&self, cx: &mut gpui::App) {
        if self.is_hidden_password() {
            return;
        }
        let range = self.selection_range();
        if !range.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(self.text[range].to_string()));
        }
    }

    pub(super) fn cut_selected_to_clipboard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_hidden_password() {
            return;
        }
        let range = self.selection_range();
        if !range.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(self.text[range].to_string()));
            self.delete_selection();
            self.emit_change(window, cx);
            cx.notify();
        }
    }

    pub(super) fn paste_from_clipboard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(ref cb) = self.on_paste {
            if cb(window, cx) {
                return;
            }
        }
        self.marked_text = None;
        if let Some(item) = cx.read_from_clipboard() {
            if let Some(pasted) = item.text() {
                self.insert_text(&pasted);
                self.emit_change(window, cx);
                cx.notify();
            }
        }
    }

    fn clipboard_has_content(&self, cx: &gpui::App) -> bool {
        if let Some(item) = cx.read_from_clipboard() {
            if item.text().is_some_and(|t| !t.is_empty()) || !item.entries.is_empty() {
                return true;
            }
        }
        #[cfg(target_os = "macos")]
        if self.on_paste.is_some() && crate::ui::terminal_view::read_macos_pasteboard_image().is_some() {
            return true;
        }
        false
    }

    fn apply_context_menu_action(
        &mut self,
        action: NativeTextMenuAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.focus_handle, cx);
        match action {
            NativeTextMenuAction::Cut => self.cut_selected_to_clipboard(window, cx),
            NativeTextMenuAction::Copy => self.copy_selected_to_clipboard(cx),
            NativeTextMenuAction::Paste => self.paste_from_clipboard(window, cx),
            NativeTextMenuAction::SelectAll => {
                self.marked_text = None;
                self.select_all();
                cx.notify();
            }
            NativeTextMenuAction::CopyBlock => self.copy_selected_to_clipboard(cx),
        }
    }

    fn handle_right_click(
        &mut self,
        ev: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.focus_handle, cx);
        self.emit_focus(window, cx);
        if !self.has_selection() {
            let idx = self.byte_index_for_point(ev.position);
            self.move_cursor(idx, false);
        }
        cx.notify();
        cx.stop_propagation();

        #[cfg(target_os = "macos")]
        {
            let has_sel = self.has_selection() && !self.is_hidden_password();
            let can_paste = self.clipboard_has_content(cx);
            let has_text = !self.text.is_empty();
            let is_zh = matches!(self.lang, Lang::Zh);
            let rx = popup_native_macos_text_menu(true, has_sel, can_paste, has_text, is_zh);
            cx.spawn_in(window, async move |this, cx| {
                if let Ok(Some(action)) = rx.recv().await {
                    let _ = this.update_in(cx, |view, window, cx| {
                        view.apply_context_menu_action(action, window, cx);
                    });
                }
            })
            .detach();
        }
        #[cfg(not(target_os = "macos"))]
        {
            self.text_menu_pos = Some(ev.position);
            cx.notify();
        }
    }

    #[cfg(not(target_os = "macos"))]
    fn render_fallback_context_menu(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let pos = self.text_menu_pos?;
        let t = self.theme;
        let lang = self.lang;
        let has_sel = self.has_selection() && !self.is_hidden_password();
        let can_paste = self.clipboard_has_content(cx);
        let has_text = !self.text.is_empty();
        let id_prefix = self.id.clone();

        let item = |suffix: &str,
                    label: &'static str,
                    shortcut: &'static str,
                    enabled: bool,
                    action: NativeTextMenuAction,
                    cx: &mut Context<Self>| {
            div()
                .id(SharedString::from(format!("{id_prefix}-ctx-{suffix}")))
                .w_full()
                .px(px(10.0))
                .py(px(5.5))
                .rounded(px(6.0))
                .flex()
                .items_center()
                .justify_between()
                .gap(px(14.0))
                .text_size(px(12.0))
                .text_color(rgb(if enabled { t.text } else { t.text_faint }))
                .when(enabled, |el| {
                    el.cursor_pointer()
                        .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.text_menu_pos = None;
                            this.apply_context_menu_action(action, window, cx);
                        }))
                })
                .child(label)
                .child(
                    div()
                        .text_size(px(10.5))
                        .text_color(rgb(t.text_faint))
                        .child(shortcut),
                )
        };

        Some(
            deferred(
                anchored()
                    .position(pos)
                    .snap_to_window_with_margin(px(8.0))
                    .child(
                        div()
                            .id(SharedString::from(format!("{id_prefix}-ctx-menu")))
                            .w(px(164.0))
                            .p(px(5.0))
                            .rounded(px(10.0))
                            .bg(rgb(t.sidebar_bg))
                            .border_1()
                            .border_color(rgb(t.border))
                            .shadow_lg()
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                            .child(item("cut", lang.pick("Cut", "剪切"), "Ctrl+X", has_sel, NativeTextMenuAction::Cut, cx))
                            .child(item("copy", lang.pick("Copy", "复制"), "Ctrl+C", has_sel, NativeTextMenuAction::Copy, cx))
                            .child(item("paste", lang.pick("Paste", "粘贴"), "Ctrl+V", can_paste, NativeTextMenuAction::Paste, cx))
                            .child(div().w_full().h(px(1.0)).my(px(2.0)).bg(rgb(t.border_subtle)))
                            .child(item("all", lang.pick("Select All", "全选"), "Ctrl+A", has_text, NativeTextMenuAction::SelectAll, cx)),
                    ),
            )
            .with_priority(90)
            .into_any_element(),
        )
    }

    fn handle_key_down(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let ks = &ev.keystroke;
        let is_macos = cfg!(target_os = "macos");
        let primary_mod = if is_macos {
            ks.modifiers.platform && !ks.modifiers.control
        } else {
            ks.modifiers.control && !ks.modifiers.platform
        };
        let ctrl_only = ks.modifiers.control && !ks.modifiers.platform && !ks.modifiers.alt;

        #[cfg(not(target_os = "macos"))]
        if self.text_menu_pos.is_some() {
            self.text_menu_pos = None;
            cx.notify();
        }

        if self.marked_text.is_some()
            && !ks.modifiers.platform
            && !ks.modifiers.control
            && !ks.modifiers.alt
        {
            return;
        }

        match ks.key.to_ascii_lowercase().as_str() {
            "escape" => {
                cx.stop_propagation();
                self.marked_text = None;
                if let Some(cb) = self.on_cancel.as_ref().map(Rc::clone) {
                    window.defer(cx, move |window, cx| {
                        cb(window, cx);
                    });
                }
            }
            "tab" => {
                if let Some(cb) = self.on_tab.as_ref().map(Rc::clone) {
                    cx.stop_propagation();
                    self.marked_text = None;
                    let shift = ks.modifiers.shift;
                    window.defer(cx, move |window, cx| {
                        cb(shift, window, cx);
                    });
                }
            }
            "enter" | "return" => {
                cx.stop_propagation();
                if self.multiline && (ks.modifiers.shift || ks.modifiers.alt || ks.modifiers.control) {
                    self.insert_newline(window, cx);
                    return;
                }
                if let Some(m) = self.marked_text.take() {
                    self.insert_text(&m);
                    self.emit_change(window, cx);
                }
                let val = self.text.clone();
                let cb = if ks.modifiers.shift {
                    self.on_shift_submit.as_ref().or(self.on_submit.as_ref())
                } else {
                    self.on_submit.as_ref()
                }
                .map(Rc::clone);
                if let Some(cb) = cb {
                    window.defer(cx, move |window, cx| {
                        cb(val, window, cx);
                    });
                }
            }
            // Select All: Cmd+A on macOS, Ctrl+A on Windows/Linux
            "a" if primary_mod => {
                cx.stop_propagation();
                self.marked_text = None;
                self.select_all();
                cx.notify();
            }
            // macOS Emacs/Cocoa Ctrl+A: beginning of current line
            "a" if is_macos && ctrl_only => {
                cx.stop_propagation();
                self.marked_text = None;
                let target = self.line_start_at(self.cursor);
                self.move_cursor(target, ks.modifiers.shift);
                cx.notify();
            }
            // Ctrl+E: end of current line (macOS Cocoa + Unix/Emacs)
            "e" if ctrl_only => {
                cx.stop_propagation();
                self.marked_text = None;
                let target = self.line_end_at(self.cursor);
                self.move_cursor(target, ks.modifiers.shift);
                cx.notify();
            }
            // macOS Emacs/Cocoa Ctrl+B / Ctrl+F: backward / forward char
            "b" if is_macos && ctrl_only => {
                cx.stop_propagation();
                self.marked_text = None;
                let target = self.prev_char_boundary(self.cursor);
                self.move_cursor(target, ks.modifiers.shift);
                cx.notify();
            }
            "f" if is_macos && ctrl_only => {
                cx.stop_propagation();
                self.marked_text = None;
                let target = self.next_char_boundary(self.cursor);
                self.move_cursor(target, ks.modifiers.shift);
                cx.notify();
            }
            // macOS Emacs/Cocoa Ctrl+P / Ctrl+N: previous / next line (or autocomplete menu)
            "p" if is_macos && ctrl_only => {
                if let Some(ref cb) = self.on_arrow_up_down {
                    if cb(false, window, cx) {
                        cx.stop_propagation();
                        return;
                    }
                }
                if self.move_vertical_line(false, ks.modifiers.shift) {
                    cx.stop_propagation();
                    cx.notify();
                }
            }
            "n" if is_macos && ctrl_only => {
                if let Some(ref cb) = self.on_arrow_up_down {
                    if cb(true, window, cx) {
                        cx.stop_propagation();
                        return;
                    }
                }
                if self.move_vertical_line(true, ks.modifiers.shift) {
                    cx.stop_propagation();
                    cx.notify();
                }
            }
            // Ctrl+J: insert newline in multiline mode
            "j" if ctrl_only && self.multiline => {
                cx.stop_propagation();
                self.insert_newline(window, cx);
            }
            // macOS Cocoa Ctrl+K: kill from cursor to end of line (or join line if at EOL)
            "k" if is_macos && ctrl_only => {
                cx.stop_propagation();
                self.marked_text = None;
                let mut changed = false;
                if self.delete_selection() {
                    changed = true;
                } else {
                    let le = self.line_end_at(self.cursor);
                    if self.cursor < le {
                        let c = self.cursor;
                        self.text.replace_range(c..le, "");
                        changed = true;
                    } else if self.cursor < self.text.len() {
                        let next = self.next_char_boundary(self.cursor);
                        let c = self.cursor;
                        self.text.replace_range(c..next, "");
                        changed = true;
                    }
                }
                if changed {
                    self.preferred_x = None;
                    self.emit_change(window, cx);
                    cx.notify();
                }
            }
            // Ctrl+U: kill to start of current line (multiline) or clear entire input (single-line)
            "u" if ctrl_only => {
                cx.stop_propagation();
                self.marked_text = None;
                let mut changed = false;
                if self.multiline {
                    let ls = self.line_start_at(self.cursor);
                    if ls < self.cursor {
                        let c = self.cursor;
                        self.text.replace_range(ls..c, "");
                        self.cursor = ls;
                        self.anchor = ls;
                        changed = true;
                    }
                } else if !self.text.is_empty() {
                    self.text.clear();
                    self.cursor = 0;
                    self.anchor = 0;
                    changed = true;
                }
                if changed {
                    self.preferred_x = None;
                    self.emit_change(window, cx);
                    cx.notify();
                }
            }
            // Ctrl+W: delete previous word
            "w" if ctrl_only => {
                cx.stop_propagation();
                self.marked_text = None;
                let mut changed = false;
                if self.delete_selection() {
                    changed = true;
                } else {
                    let prev = self.prev_word_boundary(self.cursor);
                    let c = self.cursor;
                    if prev < c {
                        self.text.replace_range(prev..c, "");
                        self.cursor = prev;
                        self.anchor = prev;
                        changed = true;
                    }
                }
                if changed {
                    self.preferred_x = None;
                    self.emit_change(window, cx);
                    cx.notify();
                }
            }
            // macOS Cocoa Ctrl+H (backspace) & Ctrl+D (forward delete)
            "h" if is_macos && ctrl_only => {
                cx.stop_propagation();
                let mut changed = false;
                if self.marked_text.is_some() {
                    self.marked_text = None;
                } else if self.delete_selection() {
                    changed = true;
                } else if self.cursor > 0 {
                    let prev = self.prev_char_boundary(self.cursor);
                    let c = self.cursor;
                    self.text.replace_range(prev..c, "");
                    self.cursor = prev;
                    self.anchor = prev;
                    changed = true;
                }
                if changed {
                    self.preferred_x = None;
                    self.emit_change(window, cx);
                }
                cx.notify();
            }
            "d" if is_macos && ctrl_only => {
                cx.stop_propagation();
                let mut changed = false;
                if self.marked_text.is_some() {
                    self.marked_text = None;
                } else if self.delete_selection() {
                    changed = true;
                } else if self.cursor < self.text.len() {
                    let next = self.next_char_boundary(self.cursor);
                    let c = self.cursor;
                    self.text.replace_range(c..next, "");
                    changed = true;
                }
                if changed {
                    self.preferred_x = None;
                    self.emit_change(window, cx);
                }
                cx.notify();
            }
            "c" if primary_mod => {
                cx.stop_propagation();
                self.copy_selected_to_clipboard(cx);
            }
            "x" if primary_mod => {
                cx.stop_propagation();
                self.cut_selected_to_clipboard(window, cx);
            }
            "v" if primary_mod || ks.modifiers.control => {
                cx.stop_propagation();
                self.paste_from_clipboard(window, cx);
            }
            "up" => {
                if let Some(ref cb) = self.on_arrow_up_down {
                    if cb(false, window, cx) {
                        cx.stop_propagation();
                        return;
                    }
                }
                if self.multiline {
                    cx.stop_propagation();
                    if is_macos && ks.modifiers.platform {
                        self.move_cursor(0, ks.modifiers.shift);
                    } else {
                        self.move_vertical_line(false, ks.modifiers.shift);
                    }
                    cx.notify();
                }
            }
            "down" => {
                if let Some(ref cb) = self.on_arrow_up_down {
                    if cb(true, window, cx) {
                        cx.stop_propagation();
                        return;
                    }
                }
                if self.multiline {
                    cx.stop_propagation();
                    if is_macos && ks.modifiers.platform {
                        let len = self.text.len();
                        self.move_cursor(len, ks.modifiers.shift);
                    } else {
                        self.move_vertical_line(true, ks.modifiers.shift);
                    }
                    cx.notify();
                }
            }
            "left" => {
                cx.stop_propagation();
                let shift = ks.modifiers.shift;
                if !shift && self.has_selection() && !ks.modifiers.platform && !ks.modifiers.alt {
                    let start = self.selection_range().start;
                    self.move_cursor(start, false);
                } else if is_macos && ks.modifiers.platform {
                    let target = self.line_start_at(self.cursor);
                    self.move_cursor(target, shift);
                } else if ks.modifiers.alt || (!is_macos && ks.modifiers.control) {
                    let target = self.prev_word_boundary(self.cursor);
                    self.move_cursor(target, shift);
                } else {
                    let target = self.prev_char_boundary(self.cursor);
                    self.move_cursor(target, shift);
                }
                cx.notify();
            }
            "right" => {
                cx.stop_propagation();
                let shift = ks.modifiers.shift;
                if !shift && self.has_selection() && !ks.modifiers.platform && !ks.modifiers.alt {
                    let end = self.selection_range().end;
                    self.move_cursor(end, false);
                } else if is_macos && ks.modifiers.platform {
                    let target = self.line_end_at(self.cursor);
                    self.move_cursor(target, shift);
                } else if ks.modifiers.alt || (!is_macos && ks.modifiers.control) {
                    let target = self.next_word_boundary(self.cursor);
                    self.move_cursor(target, shift);
                } else {
                    let target = self.next_char_boundary(self.cursor);
                    self.move_cursor(target, shift);
                }
                cx.notify();
            }
            "home" => {
                cx.stop_propagation();
                let target = if ks.modifiers.control || ks.modifiers.platform {
                    0
                } else {
                    self.line_start_at(self.cursor)
                };
                self.move_cursor(target, ks.modifiers.shift);
                cx.notify();
            }
            "end" => {
                cx.stop_propagation();
                let target = if ks.modifiers.control || ks.modifiers.platform {
                    self.text.len()
                } else {
                    self.line_end_at(self.cursor)
                };
                self.move_cursor(target, ks.modifiers.shift);
                cx.notify();
            }
            "backspace" => {
                cx.stop_propagation();
                let mut changed = false;
                if self.marked_text.is_some() {
                    self.marked_text = None;
                } else if self.delete_selection() {
                    changed = true;
                } else if ks.modifiers.platform {
                    let ls = self.line_start_at(self.cursor);
                    let c = self.cursor;
                    if ls < c {
                        self.text.replace_range(ls..c, "");
                        self.cursor = ls;
                        self.anchor = ls;
                        changed = true;
                    } else if c > 0 {
                        let prev = self.prev_char_boundary(c);
                        self.text.replace_range(prev..c, "");
                        self.cursor = prev;
                        self.anchor = prev;
                        changed = true;
                    }
                } else if ks.modifiers.alt || (!is_macos && ks.modifiers.control) {
                    let prev = self.prev_word_boundary(self.cursor);
                    let c = self.cursor;
                    if prev < c {
                        self.text.replace_range(prev..c, "");
                        self.cursor = prev;
                        self.anchor = prev;
                        changed = true;
                    }
                } else if self.cursor > 0 {
                    let prev = self.prev_char_boundary(self.cursor);
                    let c = self.cursor;
                    self.text.replace_range(prev..c, "");
                    self.cursor = prev;
                    self.anchor = prev;
                    changed = true;
                }
                if changed {
                    self.preferred_x = None;
                    self.emit_change(window, cx);
                }
                cx.notify();
            }
            "delete" => {
                cx.stop_propagation();
                let mut changed = false;
                if self.marked_text.is_some() {
                    self.marked_text = None;
                } else if self.delete_selection() {
                    changed = true;
                } else if ks.modifiers.alt || (!is_macos && ks.modifiers.control) {
                    let next = self.next_word_boundary(self.cursor);
                    let c = self.cursor;
                    if c < next {
                        self.text.replace_range(c..next, "");
                        changed = true;
                    }
                } else if self.cursor < self.text.len() {
                    let next = self.next_char_boundary(self.cursor);
                    let c = self.cursor;
                    self.text.replace_range(c..next, "");
                    changed = true;
                }
                if changed {
                    self.preferred_x = None;
                    self.emit_change(window, cx);
                }
                cx.notify();
            }
            _ => {}
        }
    }

    fn render_multiline(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let t = self.theme;
        let focus = self.focus_handle.clone();
        let entity = cx.entity().clone();
        let bounds_cell = self.bounds.clone();
        let preedit = self.marked_text.clone();
        let placeholder = self.placeholder.clone();
        let sel = self.selection_range();
        let is_empty = self.text.is_empty() && preedit.is_none();
        let has_sel = !sel.is_empty() && preedit.is_none();
        let focused = self.focus_handle.is_focused(window);
        let sel_bg: Hsla = rgba((t.accent << 8) | if t.dark { 0x5A } else { 0x3D }).into();
        let line_h = (self.font_size * 1.42).round().max(18.0);
        let max_lines = self.max_lines.max(1) as f32;
        let max_h = line_h * max_lines + 10.0;
        let min_h = self.height.max(line_h + 8.0);

        // Build display string (with inline IME preedit if composing) + trailing ZWSP sentinel
        // so `position_for_index(caret_idx)` is always valid even at EOF or empty trailing lines.
        let mut rendered = String::new();
        let mut highlights: Vec<(std::ops::Range<usize>, HighlightStyle)> = Vec::new();
        let caret_display_idx: usize;

        if let Some(ref m) = preedit {
            rendered.push_str(&self.text[..sel.start]);
            let pre_start = rendered.len();
            rendered.push_str(m);
            let pre_end = rendered.len();
            caret_display_idx = pre_end;
            rendered.push_str(&self.text[sel.end..]);
            highlights.push((
                pre_start..pre_end,
                HighlightStyle {
                    background_color: Some(rgba(t.accent_soft).into()),
                    underline: Some(UnderlineStyle {
                        thickness: px(1.0),
                        color: Some(rgb(t.accent).into()),
                        wavy: false,
                    }),
                    ..Default::default()
                },
            ));
        } else {
            rendered.push_str(&self.text);
            caret_display_idx = self.cursor.min(rendered.len());
            if has_sel {
                highlights.push((
                    sel.clone(),
                    HighlightStyle {
                        background_color: Some(sel_bg),
                        ..Default::default()
                    },
                ));
            }
        }
        rendered.push('\u{200b}');

        let styled = if highlights.is_empty() {
            StyledText::new(rendered)
        } else {
            StyledText::new(rendered).with_highlights(highlights)
        };
        let layout = styled.layout().clone();
        *self.multiline_layout.borrow_mut() = Some(layout.clone());

        let layout_for_caret = layout;
        let scroll_for_caret = self.scroll_handle.clone();
        let caret_color = rgb(t.accent);
        let caret_h = px(self.font_size + 3.0);
        let draw_caret = focused && !has_sel && !is_empty;

        let scroll_id = SharedString::from(format!("{}-ml-scroll", self.id));

        div()
            .id(self.id.clone())
            .relative()
            .w_full()
            .min_w(px(0.0))
            .min_h(px(min_h))
            .max_h(px(max_h))
            .when(!self.borderless, |el| {
                el.px(px(10.0))
                    .rounded(px(7.0))
                    .bg(rgb(t.pane_bg))
                    .border_1()
                    .border_color(rgb(if focused { t.accent } else { t.border }))
            })
            .track_focus(&self.focus_handle)
            .overflow_hidden()
            .cursor_text()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, ev: &MouseDownEvent, window, cx| {
                    #[cfg(not(target_os = "macos"))]
                    {
                        this.text_menu_pos = None;
                    }
                    window.focus(&this.focus_handle, cx);
                    this.emit_focus(window, cx);
                    let idx = this.byte_index_for_point(ev.position);
                    if ev.click_count >= 3 {
                        this.select_line_at(idx);
                        this.mouse_selecting = false;
                    } else if ev.click_count == 2 {
                        this.select_word_at(idx);
                        this.mouse_selecting = false;
                    } else {
                        this.move_cursor(idx, ev.modifiers.shift);
                        this.mouse_selecting = true;
                    }
                    cx.notify();
                    cx.stop_propagation();
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, ev: &MouseDownEvent, window, cx| {
                    this.handle_right_click(ev, window, cx);
                }),
            )
            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, cx| {
                if this.mouse_selecting && ev.pressed_button == Some(MouseButton::Left) {
                    let idx = this.byte_index_for_point(ev.position);
                    if idx != this.cursor {
                        this.move_cursor(idx, true);
                        cx.notify();
                    }
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, _| {
                    this.mouse_selecting = false;
                }),
            )
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                this.handle_key_down(ev, window, cx);
            }))
            .child(
                div()
                    .id(scroll_id)
                    .w_full()
                    .min_h(px(min_h))
                    .max_h(px(max_h))
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll_handle)
                    .py(px(5.0))
                    .pr(px(2.0))
                    .text_size(px(self.font_size))
                    .line_height(px(line_h))
                    .text_color(rgb(if is_empty { t.text_faint } else { t.text }))
                    .when(is_empty, |el| {
                        el.flex()
                            .items_center()
                            .when(focused, |row| {
                                row.child(
                                    div()
                                        .w(px(1.5))
                                        .h(px(self.font_size + 2.0))
                                        .mr(px(1.0))
                                        .bg(rgb(t.accent)),
                                )
                            })
                            .child(placeholder)
                    })
                    .when(!is_empty, |el| el.child(styled)),
            )
            .child(
                canvas(
                    move |b, _, _| {
                        bounds_cell.set(b);
                    },
                    move |b, _, window, cx| {
                        window.handle_input(&focus, ElementInputHandler::new(b, entity.clone()), cx);
                        if draw_caret {
                            let caret_pt = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                layout_for_caret.position_for_index(caret_display_idx)
                            }))
                            .ok()
                            .flatten();
                            if let Some(pos) = caret_pt {
                                // Auto-scroll vertically if caret moved outside visible bounds
                                let top_y = b.origin.y + px(4.0);
                                let bot_y = b.origin.y + b.size.height - px(4.0);
                                if pos.y < top_y {
                                    let mut off = scroll_for_caret.offset();
                                    off.y += top_y - pos.y;
                                    scroll_for_caret.set_offset(off);
                                } else if pos.y + caret_h > bot_y {
                                    let mut off = scroll_for_caret.offset();
                                    off.y -= (pos.y + caret_h) - bot_y;
                                    scroll_for_caret.set_offset(off);
                                }
                                if pos.y + caret_h >= b.origin.y && pos.y <= b.origin.y + b.size.height {
                                    let y_off = ((px(line_h) - caret_h) * 0.5).max(px(0.0));
                                    window.paint_quad(fill(
                                        Bounds::new(
                                            point(pos.x, pos.y + y_off),
                                            size(px(1.5), caret_h),
                                        ),
                                        caret_color,
                                    ));
                                }
                            }
                        }
                    },
                )
                .absolute()
                .inset_0(),
            )
            .when_some(
                {
                    #[cfg(not(target_os = "macos"))]
                    {
                        self.render_fallback_context_menu(cx)
                    }
                    #[cfg(target_os = "macos")]
                    {
                        None::<AnyElement>
                    }
                },
                |el, menu| el.child(menu),
            )
            .into_any_element()
    }
}

impl Focusable for TextInputView {
    fn focus_handle(&self, _cx: &gpui::App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl EntityInputHandler for TextInputView {
    fn text_for_range(
        &mut self,
        range: std::ops::Range<usize>,
        adjusted_range: &mut Option<std::ops::Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        let start = self.utf16_to_byte(range.start);
        let end = self.utf16_to_byte(range.end);
        let clamped = start.min(end)..start.max(end);
        *adjusted_range = Some(self.byte_to_utf16(clamped.start)..self.byte_to_utf16(clamped.end));
        Some(self.text[clamped].to_string())
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let sel = self.selection_range();
        Some(UTF16Selection {
            range: self.byte_to_utf16(sel.start)..self.byte_to_utf16(sel.end),
            reversed: self.cursor < self.anchor,
        })
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<std::ops::Range<usize>> {
        self.marked_text.as_ref().map(|m| {
            let base = self.byte_to_utf16(self.selection_range().start);
            base..base + m.encode_utf16().count()
        })
    }

    fn unmark_text(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if self.marked_text.take().is_some() {
            cx.notify();
        }
    }

    fn replace_text_in_range(
        &mut self,
        range: Option<std::ops::Range<usize>>,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.marked_text = None;
        let clean = self.sanitize_incoming(text);
        if let Some(r16) = range {
            let s = self.utf16_to_byte(r16.start);
            let e = self.utf16_to_byte(r16.end);
            let br = s.min(e)..s.max(e);
            self.text.replace_range(br.clone(), &clean);
            let pos = br.start + clean.len();
            self.cursor = pos;
            self.anchor = pos;
            self.preferred_x = None;
        } else {
            self.insert_text(&clean);
        }
        self.emit_change(window, cx);
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<std::ops::Range<usize>>,
        new_text: &str,
        _new_selected_range: Option<std::ops::Range<usize>>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(r16) = range {
            let s = self.utf16_to_byte(r16.start);
            let e = self.utf16_to_byte(r16.end);
            let br = s.min(e)..s.max(e);
            if !br.is_empty() {
                self.text.replace_range(br.clone(), "");
                self.cursor = br.start;
                self.anchor = br.start;
            }
        } else if !new_text.is_empty() {
            self.delete_selection();
        }
        self.marked_text = if new_text.is_empty() {
            None
        } else {
            Some(new_text.to_string())
        };
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        _range_utf16: std::ops::Range<usize>,
        element_bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        if self.multiline {
            let maybe_layout = self.multiline_layout.borrow().clone();
        if let Some(layout) = maybe_layout {
                if let Some(pt) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    layout.position_for_index(self.cursor)
                }))
                .ok()
                .flatten()
                {
                    return Some(Bounds::new(pt, size(px(2.0), px(self.font_size + 4.0))));
                }
            }
        }
        Some(element_bounds)
    }

    fn character_index_for_point(
        &mut self,
        point: Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        let byte_idx = self.byte_index_for_point(point);
        Some(self.byte_to_utf16(byte_idx))
    }
}

impl Render for TextInputView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.multiline && !self.is_hidden_password() {
            return self.render_multiline(window, cx);
        }

        let t = self.theme;
        let focus = self.focus_handle.clone();
        let entity = cx.entity().clone();
        let bounds_cell = self.bounds.clone();
        let preedit = self.marked_text.clone();
        let placeholder = self.placeholder.clone();
        let display = self.display_text();
        let sel = self.selection_range();
        let d_start = self.text_byte_to_display_byte(sel.start);
        let d_end = self.text_byte_to_display_byte(sel.end);
        let d_cursor = self.text_byte_to_display_byte(self.cursor);

        let before = display[..d_start].to_string();
        let selected = display[d_start..d_end].to_string();
        let after = display[d_end..].to_string();
        let is_empty = self.text.is_empty() && preedit.is_none();
        let has_sel = !selected.is_empty();
        let focused = self.focus_handle.is_focused(window);
        let sel_bg = rgba((t.accent << 8) | if t.dark { 0x5A } else { 0x3D });
        let show_toggle = self.masked && !self.text.is_empty();
        let pad_l = if self.borderless { 0.0 } else { 10.0 };
        let right_pad = if show_toggle {
            48.0
        } else if self.borderless {
            2.0
        } else {
            10.0
        };

        // Shape the displayed line for accurate click-to-position and horizontal caret auto-scroll
        let run = TextRun {
            len: display.len(),
            font: window.text_style().font(),
            color: rgb(t.text).into(),
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let runs = [run];
        let shaped = window.text_system().shape_line(
            display.clone().into(),
            px(self.font_size),
            if display.is_empty() { &[] } else { &runs },
            None,
        );
        let caret_x = f32::from(shaped.x_for_index(d_cursor));
        let total_w = f32::from(shaped.width);
        let box_w = f32::from(self.bounds.get().size.width);
        let vis_w = (box_w - pad_l - right_pad).max(40.0);
        let mut sx = self.scroll_x.get();
        if total_w <= vis_w {
            sx = 0.0;
        } else {
            if caret_x - sx > vis_w - 4.0 {
                sx = caret_x - (vis_w - 4.0);
            } else if caret_x - sx < 2.0 {
                sx = (caret_x - 2.0).max(0.0);
            }
            sx = sx.clamp(0.0, (total_w - vis_w + 6.0).max(0.0));
        }
        self.scroll_x.set(sx);
        *self.last_shaped.borrow_mut() = Some(shaped);

        let toggle_id = SharedString::from(format!("{}-pw-toggle", self.id));
        let toggle_lbl = if self.revealed {
            self.hide_label.clone()
        } else {
            self.reveal_label.clone()
        };

        div()
            .id(self.id.clone())
            .relative()
            .w_full()
            .min_w(px(0.0))
            .h(px(self.height))
            .when(!self.borderless, |el| {
                el.pl(px(10.0))
                    .pr(px(if show_toggle { 6.0 } else { 10.0 }))
                    .rounded(px(7.0))
                    .bg(rgb(t.pane_bg))
                    .border_1()
                    .border_color(rgb(if focused { t.accent } else { t.border }))
            })
            .track_focus(&self.focus_handle)
            .flex()
            .items_center()
            .gap(px(4.0))
            .overflow_hidden()
            .cursor_text()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, ev: &MouseDownEvent, window, cx| {
                    #[cfg(not(target_os = "macos"))]
                    {
                        this.text_menu_pos = None;
                    }
                    window.focus(&this.focus_handle, cx);
                    this.emit_focus(window, cx);
                    let idx = this.byte_index_for_x(ev.position.x);
                    if ev.click_count >= 3 {
                        this.select_all();
                        this.mouse_selecting = false;
                    } else if ev.click_count == 2 {
                        this.select_word_at(idx);
                        this.mouse_selecting = false;
                    } else {
                        this.move_cursor(idx, ev.modifiers.shift);
                        this.mouse_selecting = true;
                    }
                    cx.notify();
                    cx.stop_propagation();
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, ev: &MouseDownEvent, window, cx| {
                    this.handle_right_click(ev, window, cx);
                }),
            )
            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, cx| {
                if this.mouse_selecting && ev.pressed_button == Some(MouseButton::Left) {
                    let idx = this.byte_index_for_x(ev.position.x);
                    if idx != this.cursor {
                        this.move_cursor(idx, true);
                        cx.notify();
                    }
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, _| {
                    this.mouse_selecting = false;
                }),
            )
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                this.handle_key_down(ev, window, cx);
            }))
            .child(
                canvas(
                    move |b, _, _| {
                        bounds_cell.set(b);
                    },
                    move |b, _, window, cx| {
                        window.handle_input(&focus, ElementInputHandler::new(b, entity.clone()), cx);
                    },
                )
                .absolute()
                .inset_0(),
            )
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .overflow_hidden()
                    .flex()
                    .items_center()
                    .child(
                        div()
                            .ml(px(-sx))
                            .flex()
                            .items_center()
                            .whitespace_nowrap()
                            .text_size(px(self.font_size))
                            .text_color(rgb(if is_empty { t.text_faint } else { t.text }))
                            .when(is_empty, |el| {
                                el.when(focused, |row| {
                                    row.child(div().w(px(1.5)).h(px(self.font_size + 2.0)).mr(px(1.0)).bg(rgb(t.accent)))
                                })
                                .child(placeholder)
                            })
                            .when(!is_empty, |el| {
                                el.when(!before.is_empty(), |row| row.child(before))
                                    .when(has_sel, |row| {
                                        row.child(
                                            div()
                                                .rounded(px(2.5))
                                                .bg(sel_bg)
                                                .text_color(rgb(t.text))
                                                .child(selected),
                                        )
                                    })
                                    .when_some(preedit, |row, m| {
                                        row.child(
                                            div()
                                                .bg(rgba(t.accent_soft))
                                                .border_b_1()
                                                .border_color(rgb(t.accent))
                                                .text_color(rgb(t.text))
                                                .child(m),
                                        )
                                    })
                                    .when(!has_sel && focused, |row| {
                                        row.child(div().w(px(1.5)).h(px(self.font_size + 2.0)).bg(rgb(t.accent)))
                                    })
                                    .when(!after.is_empty(), |row| row.child(after))
                            }),
                    ),
            )
            .when(show_toggle, |el| {
                el.child(
                    div()
                        .id(toggle_id)
                        .flex_shrink_0()
                        .px(px(5.0))
                        .py(px(2.0))
                        .rounded(px(4.0))
                        .text_size(px(10.0))
                        .text_color(rgb(t.text_dim))
                        .cursor_pointer()
                        .hover(move |s| s.bg(rgb(t.sidebar_hover)).text_color(rgb(t.text)))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.revealed = !this.revealed;
                            cx.notify();
                        }))
                        .child(toggle_lbl),
                )
            })
            .when_some(
                {
                    #[cfg(not(target_os = "macos"))]
                    {
                        self.render_fallback_context_menu(cx)
                    }
                    #[cfg(target_os = "macos")]
                    {
                        None::<AnyElement>
                    }
                },
                |el, menu| el.child(menu),
            )
            .into_any_element()
    }
}

fn snap_char_boundary_str(s: &str, idx: usize) -> usize {
    let mut i = idx.min(s.len());
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

fn char_word_class(c: char) -> u8 {
    if c == '\n' {
        0
    } else if c.is_whitespace() {
        1
    } else if matches!(c as u32, 0x4E00..=0x9FFF | 0x3400..=0x4DBF | 0x3040..=0x30FF | 0xAC00..=0xD7AF) {
        2
    } else if c.is_alphanumeric() || c == '_' {
        3
    } else {
        4
    }
}

/// Native word-selection bounds at byte index `idx` (double-click word selection).
pub(super) fn input_word_bounds_at(s: &str, idx: usize) -> (usize, usize) {
    if s.is_empty() {
        return (0, 0);
    }
    let mut i = snap_char_boundary_str(s, idx);
    if i >= s.len() {
        i = s.char_indices().next_back().map(|(p, _)| p).unwrap_or(0);
    }
    let ch = match s[i..].chars().next() {
        Some(c) => c,
        None => return (0, s.len()),
    };
    if ch == '\n' {
        if i > 0 {
            let prev = s[..i].char_indices().next_back().map(|(p, _)| p).unwrap_or(0);
            if s[prev..i].chars().next() != Some('\n') {
                return input_word_bounds_at(s, prev);
            }
        }
        return (i, i);
    }
    let cls = char_word_class(ch);
    let start = s[..i]
        .char_indices()
        .rev()
        .take_while(|&(_, c)| char_word_class(c) == cls)
        .last()
        .map(|(p, _)| p)
        .unwrap_or(i);
    let end = s[i..]
        .char_indices()
        .find(|&(_, c)| char_word_class(c) != cls)
        .map(|(p, _)| i + p)
        .unwrap_or(s.len());
    (start, end)
}

#[cfg(test)]
mod tests {
    use super::input_word_bounds_at;

    #[test]
    fn double_click_selects_exact_word_or_cjk_run() {
        let s = "hello world_123\nsecond line";
        assert_eq!(input_word_bounds_at(s, 1), (0, 5));
        assert_eq!(input_word_bounds_at(s, 8), (6, 15));
        assert_eq!(input_word_bounds_at(s, 18), (16, 22));
        // Space selects whitespace run, not whole document
        assert_eq!(input_word_bounds_at(s, 5), (5, 6));
    }
}
