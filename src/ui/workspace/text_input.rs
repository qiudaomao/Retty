use super::*;

/// Reusable IME-capable single-line text input with full cursor, selection, click-to-position,
/// drag-selection, horizontal caret scrolling, optional password masking with Show/Hide toggle,
/// Word/Line navigation, Cmd/Ctrl+A/C/X/V, Tab/Shift+Tab cycling, Enter, and Esc.
pub(super) struct TextInputView {
    pub(super) id: SharedString,
    pub(super) text: String,
    pub(super) anchor: usize,
    pub(super) cursor: usize,
    pub(super) marked_text: Option<String>,
    pub(super) placeholder: SharedString,
    pub(super) theme: Theme,
    pub(super) height: f32,
    pub(super) font_size: f32,
    pub(super) borderless: bool,
    pub(super) masked: bool,
    pub(super) revealed: bool,
    pub(super) reveal_label: SharedString,
    pub(super) hide_label: SharedString,
    pub(super) mouse_selecting: bool,
    pub(super) focus_handle: FocusHandle,
    pub(super) bounds: Rc<Cell<Bounds<Pixels>>>,
    pub(super) last_shaped: Rc<RefCell<Option<ShapedLine>>>,
    pub(super) scroll_x: Cell<f32>,
    pub(super) on_change: Option<Box<dyn Fn(String, &mut Window, &mut gpui::App)>>,
    pub(super) on_submit: Option<Box<dyn Fn(String, &mut Window, &mut gpui::App)>>,
    pub(super) on_shift_submit: Option<Box<dyn Fn(String, &mut Window, &mut gpui::App)>>,
    pub(super) on_cancel: Option<Box<dyn Fn(&mut Window, &mut gpui::App)>>,
    pub(super) on_tab: Option<Box<dyn Fn(bool, &mut Window, &mut gpui::App)>>,
    pub(super) on_paste: Option<Box<dyn Fn(&mut Window, &mut gpui::App) -> bool>>,
    pub(super) on_arrow_up_down: Option<Box<dyn Fn(bool, &mut Window, &mut gpui::App) -> bool>>,
    pub(super) on_focus: Option<Box<dyn Fn(&mut Window, &mut gpui::App)>>,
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
            height: 30.0,
            font_size: 12.0,
            borderless: false,
            masked: false,
            revealed: false,
            reveal_label: "Show".into(),
            hide_label: "Hide".into(),
            mouse_selecting: false,
            focus_handle: cx.focus_handle(),
            bounds: Rc::new(Cell::new(Bounds::default())),
            last_shaped: Rc::new(RefCell::new(None)),
            scroll_x: Cell::new(0.0),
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
            let mut clamped = disp_idx.min(self.text.len());
            while clamped > 0 && !self.text.is_char_boundary(clamped) {
                clamped -= 1;
            }
            clamped
        }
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

    pub(super) fn prev_word_boundary(&self, idx: usize) -> usize {
        let slice = &self.text[..idx.min(self.text.len())];
        let mut iter = slice.char_indices().rev().peekable();
        while let Some(&(_, c)) = iter.peek() {
            if c.is_whitespace() {
                iter.next();
            } else {
                break;
            }
        }
        let mut pos = 0;
        for (i, c) in iter {
            if c.is_whitespace() || matches!(c, '/' | '-' | '_' | '@' | ':' | '.') {
                pos = i + c.len_utf8();
                break;
            }
            pos = i;
        }
        pos
    }

    pub(super) fn next_word_boundary(&self, idx: usize) -> usize {
        let clamped = idx.min(self.text.len());
        let slice = &self.text[clamped..];
        let mut iter = slice.char_indices().peekable();
        while let Some(&(_, c)) = iter.peek() {
            if c.is_whitespace() {
                iter.next();
            } else {
                break;
            }
        }
        for (i, c) in iter {
            if c.is_whitespace() || matches!(c, '/' | '-' | '_' | '@' | ':' | '.') {
                return clamped + i;
            }
        }
        self.text.len()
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
        true
    }

    pub(super) fn insert_text(&mut self, incoming: &str) {
        let clean: String = incoming.chars().filter(|c| !c.is_control()).collect();
        let range = self.selection_range();
        self.text.replace_range(range.clone(), &clean);
        let new_pos = range.start + clean.len();
        self.cursor = new_pos;
        self.anchor = new_pos;
    }

    pub(super) fn select_all(&mut self) {
        self.anchor = 0;
        self.cursor = self.text.len();
    }

    pub(super) fn set_text(&mut self, text: String, cx: &mut Context<Self>) {
        let len = text.len();
        self.text = text;
        self.cursor = len;
        self.anchor = len;
        self.marked_text = None;
        self.scroll_x.set(0.0);
        cx.notify();
    }

    pub(super) fn move_cursor(&mut self, pos: usize, extend_selection: bool) {
        let clamped = pos.min(self.text.len());
        self.cursor = clamped;
        if !extend_selection {
            self.anchor = clamped;
        }
    }

    pub(super) fn emit_change(&self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(ref cb) = self.on_change {
            cb(self.text.clone(), window, cx);
        }
    }

    pub(super) fn copy_selected_to_clipboard(&self, cx: &mut gpui::App) {
        if self.is_hidden_password() {
            return;
        }
        let range = self.selection_range();
        let copied = if range.is_empty() {
            self.text.clone()
        } else {
            self.text[range].to_string()
        };
        if !copied.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(copied));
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
        let clean: String = text.chars().filter(|c| !c.is_control()).collect();
        if let Some(r16) = range {
            let s = self.utf16_to_byte(r16.start);
            let e = self.utf16_to_byte(r16.end);
            let br = s.min(e)..s.max(e);
            self.text.replace_range(br.clone(), &clean);
            let pos = br.start + clean.len();
            self.cursor = pos;
            self.anchor = pos;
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
        Some(element_bounds)
    }

    fn character_index_for_point(
        &mut self,
        point: Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        let byte_idx = self.byte_index_for_x(point.x);
        Some(self.byte_to_utf16(byte_idx))
    }
}

impl Render for TextInputView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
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
                    window.focus(&this.focus_handle, cx);
                    if let Some(ref cb) = this.on_focus {
                        cb(window, cx);
                    }
                    if ev.click_count >= 2 {
                        this.select_all();
                        this.mouse_selecting = false;
                    } else {
                        let idx = this.byte_index_for_x(ev.position.x);
                        this.move_cursor(idx, ev.modifiers.shift);
                        this.mouse_selecting = true;
                    }
                    cx.notify();
                    cx.stop_propagation();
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
                let ks = &ev.keystroke;
                let primary_mod = if cfg!(target_os = "macos") {
                    ks.modifiers.platform
                } else {
                    ks.modifiers.control
                };
                if this.marked_text.is_some()
                    && !ks.modifiers.platform
                    && !ks.modifiers.control
                    && !ks.modifiers.alt
                {
                    return;
                }
                match ks.key.to_ascii_lowercase().as_str() {
                    "escape" => {
                        cx.stop_propagation();
                        this.marked_text = None;
                        if let Some(ref cb) = this.on_cancel {
                            cb(window, cx);
                        }
                    }
                    "tab" => {
                        if let Some(ref cb) = this.on_tab {
                            cx.stop_propagation();
                            this.marked_text = None;
                            cb(ks.modifiers.shift, window, cx);
                        }
                    }
                    "enter" | "return" => {
                        cx.stop_propagation();
                        if let Some(m) = this.marked_text.take() {
                            this.insert_text(&m);
                            this.emit_change(window, cx);
                        }
                        let val = this.text.clone();
                        if ks.modifiers.shift {
                            if let Some(ref cb) = this.on_shift_submit {
                                cb(val, window, cx);
                            } else if let Some(ref cb) = this.on_submit {
                                cb(val, window, cx);
                            }
                        } else if let Some(ref cb) = this.on_submit {
                            cb(val, window, cx);
                        }
                    }
                    "a" if primary_mod => {
                        cx.stop_propagation();
                        this.marked_text = None;
                        this.select_all();
                        cx.notify();
                    }
                    "c" if primary_mod => {
                        cx.stop_propagation();
                        this.copy_selected_to_clipboard(cx);
                    }
                    "x" if primary_mod => {
                        cx.stop_propagation();
                        if !this.is_hidden_password() {
                            let range = this.selection_range();
                            if !range.is_empty() {
                                cx.write_to_clipboard(ClipboardItem::new_string(
                                    this.text[range].to_string(),
                                ));
                                this.delete_selection();
                                this.emit_change(window, cx);
                                cx.notify();
                            }
                        }
                    }
                    "v" if primary_mod || ks.modifiers.control => {
                        cx.stop_propagation();
                        this.paste_from_clipboard(window, cx);
                    }
                    "up" => {
                        if let Some(ref cb) = this.on_arrow_up_down {
                            if cb(false, window, cx) {
                                cx.stop_propagation();
                            }
                        }
                    }
                    "down" => {
                        if let Some(ref cb) = this.on_arrow_up_down {
                            if cb(true, window, cx) {
                                cx.stop_propagation();
                            }
                        }
                    }
                    "left" => {
                        cx.stop_propagation();
                        let shift = ks.modifiers.shift;
                        if !shift && this.has_selection() {
                            let start = this.selection_range().start;
                            this.move_cursor(start, false);
                        } else if cfg!(target_os = "macos") && ks.modifiers.platform {
                            this.move_cursor(0, shift);
                        } else if ks.modifiers.alt
                            || (!cfg!(target_os = "macos") && ks.modifiers.control)
                        {
                            let target = this.prev_word_boundary(this.cursor);
                            this.move_cursor(target, shift);
                        } else {
                            let target = this.prev_char_boundary(this.cursor);
                            this.move_cursor(target, shift);
                        }
                        cx.notify();
                    }
                    "right" => {
                        cx.stop_propagation();
                        let shift = ks.modifiers.shift;
                        if !shift && this.has_selection() {
                            let end = this.selection_range().end;
                            this.move_cursor(end, false);
                        } else if cfg!(target_os = "macos") && ks.modifiers.platform {
                            let len = this.text.len();
                            this.move_cursor(len, shift);
                        } else if ks.modifiers.alt
                            || (!cfg!(target_os = "macos") && ks.modifiers.control)
                        {
                            let target = this.next_word_boundary(this.cursor);
                            this.move_cursor(target, shift);
                        } else {
                            let target = this.next_char_boundary(this.cursor);
                            this.move_cursor(target, shift);
                        }
                        cx.notify();
                    }
                    "home" => {
                        cx.stop_propagation();
                        this.move_cursor(0, ks.modifiers.shift);
                        cx.notify();
                    }
                    "end" => {
                        cx.stop_propagation();
                        let len = this.text.len();
                        this.move_cursor(len, ks.modifiers.shift);
                        cx.notify();
                    }
                    "backspace" => {
                        cx.stop_propagation();
                        let mut changed = false;
                        if this.marked_text.is_some() {
                            this.marked_text = None;
                        } else if this.delete_selection() {
                            changed = true;
                        } else if ks.modifiers.platform {
                            let c = this.cursor;
                            if c > 0 {
                                this.text.replace_range(0..c, "");
                                this.cursor = 0;
                                this.anchor = 0;
                                changed = true;
                            }
                        } else if ks.modifiers.alt
                            || (!cfg!(target_os = "macos") && ks.modifiers.control)
                        {
                            let prev = this.prev_word_boundary(this.cursor);
                            let c = this.cursor;
                            if prev < c {
                                this.text.replace_range(prev..c, "");
                                this.cursor = prev;
                                this.anchor = prev;
                                changed = true;
                            }
                        } else if this.cursor > 0 {
                            let prev = this.prev_char_boundary(this.cursor);
                            let c = this.cursor;
                            this.text.replace_range(prev..c, "");
                            this.cursor = prev;
                            this.anchor = prev;
                            changed = true;
                        }
                        if changed {
                            this.emit_change(window, cx);
                        }
                        cx.notify();
                    }
                    "delete" => {
                        cx.stop_propagation();
                        let mut changed = false;
                        if this.marked_text.is_some() {
                            this.marked_text = None;
                        } else if this.delete_selection() {
                            changed = true;
                        } else if this.cursor < this.text.len() {
                            let next = this.next_char_boundary(this.cursor);
                            let c = this.cursor;
                            this.text.replace_range(c..next, "");
                            changed = true;
                        }
                        if changed {
                            this.emit_change(window, cx);
                        }
                        cx.notify();
                    }
                    "u" if ks.modifiers.control => {
                        cx.stop_propagation();
                        if !this.text.is_empty() || this.marked_text.is_some() {
                            this.text.clear();
                            this.cursor = 0;
                            this.anchor = 0;
                            this.marked_text = None;
                            this.emit_change(window, cx);
                            cx.notify();
                        }
                    }
                    _ => {}
                }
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
    }
}
